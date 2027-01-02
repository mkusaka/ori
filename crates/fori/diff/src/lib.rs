//! Ordered tree codecs and recursive differences.
#![forbid(unsafe_code)]
mod build;
mod cached;
mod direct;
pub use build::{trees_for_splice, trees_from_index};
pub use cached::{Intent, staged};
pub mod merge;
mod raw;
pub mod text;
mod walk;
use fori_core::{Error, HashKind, Id, Result};
pub use raw::{Raw, quote_path};
use std::cmp::Ordering;
pub use walk::{TreeDiff, tree_to_tree, tree_to_tree_bounded, tree_to_tree_with_directories, tree_to_tree_with_limit};

/// A read-only comparison has no way to write tree objects.
pub trait ReadTrees<H: HashKind> {
    /// Only a display-only comparison may emit repeated changes for a name.
    const DISPLAY_DUPLICATES: bool = false;

    /// Pathspecs that stat the checkout can fail even on an equal leaf.
    /// Equal subdirectories remain pruned.
    fn visit_equal_leaves(&self) -> bool {
        false
    }

    fn read_tree(&self, id: Id<H>, out: &mut Vec<u8>) -> Result<()>;
}

/// Publication checks non-gitlink leaves in batches before storing a tree.
pub trait PublishTrees<H: HashKind>: ReadTrees<H> {
    /// Return the first missing ID as `Reason::Missing`, in request order.
    fn verify(&self, ids: &[Id<H>]) -> Result<()>;
    fn store(&self, data: &[u8]) -> Result<Id<H>>;
}

pub const DIRECTORY: u32 = 0o040000;
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Item<H: HashKind> {
    pub mode: u32,
    pub id: Id<H>,
}
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct TreeEntry<'a, H: HashKind> {
    pub name: &'a [u8],
    pub item: Item<H>,
}
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Change<'a, H: HashKind> {
    pub unmerged: bool,
    pub path: &'a [u8],
    pub before: Option<Item<H>>,
    pub after: Option<Item<H>>,
}

impl<H: HashKind> Change<'_, H> {
    pub fn gitlink(&self) -> bool {
        self.before.is_some_and(|item| item.mode == 0o160000) || self.after.is_some_and(|item| item.mode == 0o160000)
    }
}

/// A directory sorts as if followed by a slash, not the terminating NUL.
pub fn base_name_compare(a: &[u8], am: u32, b: &[u8], bm: u32) -> Ordering {
    // Tree rows usually have short names or a short common prefix. Compare
    // a word inline before falling back to the general slice comparator.
    let (a, b) = match (a.split_first_chunk::<8>(), b.split_first_chunk::<8>()) {
        (Some((x, a)), Some((y, b))) => match u64::from_be_bytes(*x).cmp(&u64::from_be_bytes(*y)) {
            Ordering::Equal => (a, b),
            order => return order,
        },
        _ => (a, b),
    };
    let n = a.len().min(b.len());
    let end = |s: &[u8], m| s.get(n).copied().unwrap_or(if m == DIRECTORY { b'/' } else { 0 });
    a[..n].cmp(&b[..n]).then_with(|| end(a, am).cmp(&end(b, bm)))
}

#[test]
fn tree_name_order_keeps_the_directory_sentinel_after_a_word() {
    let names: &[&[u8]] = &[b"", b"some", b"somefile", b"somefile.txt", b"somefile1", b"somefile\xff", b"somefil\x80"];
    for a in names {
        for b in names {
            for am in [DIRECTORY, 0o100644] {
                for bm in [DIRECTORY, 0o100644] {
                    let with_end = |s: &[u8], mode| [s, if mode == DIRECTORY { b"/" } else { b"\0" }].concat();
                    assert_eq!(base_name_compare(a, am, b, bm), with_end(a, am).cmp(&with_end(b, bm)));
                }
            }
        }
    }
}
fn bad() -> Error {
    Error::corrupt("malformed tree")
}
fn valid_component(name: &[u8]) -> bool {
    !matches!(name, b"" | b"." | b"..") && !name.eq_ignore_ascii_case(b".git")
}
fn valid(name: &[u8]) -> bool {
    valid_component(name) && memchr::memchr2(0, b'/', name).is_none()
}
fn mode_text(mode: u32) -> Result<&'static [u8]> {
    match mode {
        DIRECTORY => Ok(b"40000"),
        0o100644 => Ok(b"100644"),
        0o100755 => Ok(b"100755"),
        0o120000 => Ok(b"120000"),
        0o160000 => Ok(b"160000"),
        _ => Err(bad()),
    }
}
pub fn append_entry<H: HashKind>(out: &mut Vec<u8>, entry: TreeEntry<'_, H>) -> Result<()> {
    if !valid(entry.name) {
        return Err(bad());
    }
    out.extend_from_slice(mode_text(entry.item.mode)?);
    out.push(b' ');
    out.extend_from_slice(entry.name);
    out.push(0);
    out.extend_from_slice(entry.item.id.as_bytes());
    Ok(())
}
// Include the space in every fast match: a longer octal mode may
// start with a canonical spelling and normalize to a different kind.
fn tree_mode(data: &[u8]) -> Option<(u32, &[u8])> {
    #[cfg(test)]
    walk::PARSES.set(walk::PARSES.get() + 1);
    if let Some(digits) = data.first_chunk::<8>() {
        const REGULAR: u64 = u64::from_le_bytes(*b"100644 \0");
        const EXEC: u64 = u64::from_le_bytes(*b"100755 \0");
        const LINK: u64 = u64::from_le_bytes(*b"120000 \0");
        const GITLINK: u64 = u64::from_le_bytes(*b"160000 \0");
        let word = u64::from_le_bytes(*digits);
        match word & 0x00ff_ffff_ffff_ffff {
            REGULAR => return Some((0o100644, &data[7..])),
            EXEC => return Some((0o100755, &data[7..])),
            LINK => return Some((0o120000, &data[7..])),
            GITLINK => return Some((0o160000, &data[7..])),
            _ => (),
        }
        if word & 0x0000_ffff_ffff_ffff == u64::from_le_bytes(*b"40000 \0\0") {
            return Some((DIRECTORY, &data[6..]));
        }
    }
    // Preserve checked normalization of historical modes and leading zeros.
    let mut raw = 0u32;
    let mut bytes = data.iter();
    loop {
        match bytes.next().copied() {
            Some(b' ') => break,
            Some(c @ b'0'..=b'7') => {
                raw = raw.checked_mul(8)?.checked_add(u32::from(c - b'0'))?;
            }
            _ => return None,
        }
    }
    let mode = match raw & 0o170000 {
        DIRECTORY => DIRECTORY,
        0o120000 => 0o120000,
        0o160000 => 0o160000,
        0o100000 if raw & 0o100 != 0 => 0o100755,
        0o100000 => 0o100644,
        _ => return None,
    };
    Some((mode, bytes.as_slice()))
}

#[test]
fn tree_modes_match_exact_spellings_and_normalize_historical_modes() {
    for (wire, mode) in [
        (b"100644 ".as_slice(), 0o100644),
        (b"100755 ", 0o100755),
        (b"120000 ", 0o120000),
        (b"160000 ", 0o160000),
        (b"40000 ", DIRECTORY),
        (b"040000 ", DIRECTORY),
        (b"100600 ", 0o100644),
    ] {
        assert_eq!(tree_mode(wire), Some((mode, b"".as_slice())));
        for end in [0, b'a', 255] {
            let data = [wire, &[end, b'/']].concat();
            assert_eq!(tree_mode(&data), Some((mode, &[end, b'/'][..])));
        }
    }
    for wire in [b"1006440 name".as_slice(), b"1006448 name", b"400000 name", b"7777777777777777 name"] {
        assert!(tree_mode(wire).is_none(), "{wire:?}");
    }
}

fn tree_name_end(data: &[u8]) -> Option<usize> {
    let mut tail = data;
    for offset in [0, 8] {
        let Some((word, rest)) = tail.split_first_chunk::<8>() else { break };
        let word = u64::from_le_bytes(*word);
        const ONES: u64 = u64::from_le_bytes([1; 8]);
        const HIGH: u64 = u64::from_le_bytes([0x80; 8]);
        let zero = |n: u64| n.wrapping_sub(ONES) & !n & HIGH;
        let hit = zero(word) | zero(word ^ u64::from_le_bytes([b'/'; 8]));
        // A borrow can mark a later byte, but never before the first match.
        if hit != 0 {
            return Some(offset + (hit.trailing_zeros() as usize / 8));
        }
        tail = rest;
    }
    memchr::memchr2(0, b'/', tail).map(|at| data.len() - tail.len() + at)
}

#[test]
fn short_tree_name_search_matches_reference() {
    for pair in 0..=u16::MAX {
        let mut data = [b'a'; 25];
        for at in [0, 7, 8, 15, 16, 23] {
            data[at..at + 2].copy_from_slice(&pair.to_le_bytes());
            assert_eq!(tree_name_end(&data), memchr::memchr2(0, b'/', &data));
            data[at..at + 2].fill(b'a');
        }
    }
}

#[test]
fn member_preserves_directory_order_and_checks_first_read_tail() -> Result<()> {
    use fori_core::Sha1;
    let mut tree = Vec::new();
    for (name, mode) in [(b"a".as_slice(), 0o100644), (b"a.txt", 0o100644), (b"a", DIRECTORY), (b"z", 0o100644)] {
        append_entry(&mut tree, TreeEntry { name, item: Item::<Sha1> { mode, id: Id::null() } })?;
    }
    for validated in [false, true] {
        assert_eq!(TreeIter::<Sha1>::new(&tree).member(b"a", validated)?.map(|item| item.mode), Some(DIRECTORY));
        assert!(TreeIter::<Sha1>::new(&tree).member(b"ab", validated)?.is_none());
    }
    tree.push(0);
    assert!(TreeIter::<Sha1>::new(&tree).member(b"a", false).is_err());
    Ok(())
}

mod runs;
pub use runs::TreeRuns;

pub struct TreeIter<'a, H: HashKind> {
    data: &'a [u8],
    previous: Option<(&'a [u8], u32)>,
    display_duplicates: bool,
    hash: std::marker::PhantomData<H>,
}
impl<'a, H: HashKind> TreeIter<'a, H> {
    pub fn new(data: &'a [u8]) -> Self {
        Self { data, previous: None, display_duplicates: false, hash: std::marker::PhantomData }
    }
    /// Number of unread bytes, for walkers suspending a parent tree.
    pub fn remaining(&self) -> usize {
        self.data.len()
    }
    /// Check every entry on first use. On subsequent reads of the same tree,
    /// the caller may rely on the validated ordering and skip the tail.
    pub fn member(mut self, wanted: &[u8], validated: bool) -> Result<Option<Item<H>>> {
        let mut found = None;
        while !self.data.is_empty() {
            let Some((name, mode, oid)) = self.wire() else { return Err(self.wire_error()) };
            // A tree can contain a file and a directory with the same name.
            // A miss is final only after passing where the directory sorts.
            if name == wanted {
                found = Some(Item { mode, id: Id::from_bytes(oid).ok_or_else(bad)? });
                if validated && mode == DIRECTORY {
                    break;
                }
            } else if validated && base_name_compare(name, mode, wanted, DIRECTORY).is_gt() {
                break;
            }
        }
        Ok(found)
    }
    fn wire(&mut self) -> Option<(&'a [u8], u32, &'a [u8])> {
        // Even the shortest mode, space and NUL must precede the raw ID.
        if self.data.len().saturating_sub(H::LEN) < 3 {
            return None;
        }
        let (mode, rest) = tree_mode(self.data)?;
        // Find the terminator and reject embedded separators in one scan.
        let (name, tail) = rest.split_at_checked(tree_name_end(rest)?)?;
        let tail = tail.strip_prefix(&[0])?;
        if !valid_component(name) || !self.ordered(name, mode) {
            return None;
        }
        let (oid, next) = tail.split_at_checked(H::LEN)?;
        self.data = next;
        self.previous = Some((name, mode));
        Some((name, mode, oid))
    }
    #[cold]
    fn wire_error(&self) -> Error {
        if self.data.len().saturating_sub(H::LEN) < 3 { Error::corrupt("too-short tree object") } else { bad() }
    }
    fn ordered(&self, name: &[u8], mode: u32) -> bool {
        self.previous.is_none_or(|(prev, m)| match base_name_compare(prev, m, name, mode) {
            Ordering::Greater => false,
            Ordering::Equal => self.display_duplicates,
            Ordering::Less => true,
        })
    }
    fn parse(&mut self) -> Result<TreeEntry<'a, H>> {
        let (name, mode, oid) = self.wire().ok_or_else(|| self.wire_error())?;
        Ok(TreeEntry { name, item: Item { mode, id: Id::from_bytes(oid).ok_or_else(bad)? } })
    }
}
impl<'a, H: HashKind> Iterator for TreeIter<'a, H> {
    type Item = Result<TreeEntry<'a, H>>;
    fn next(&mut self) -> Option<Self::Item> {
        if self.data.is_empty() {
            return None;
        }
        let e = self.parse();
        if e.is_err() {
            self.data = &[];
        }
        Some(e)
    }
}
