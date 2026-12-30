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
pub use walk::{tree_to_tree, tree_to_tree_bounded, tree_to_tree_with_directories, tree_to_tree_with_limit};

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

/// A directory sorts as if followed by a slash, not the terminating NUL.
pub fn base_name_compare(a: &[u8], am: u32, b: &[u8], bm: u32) -> Ordering {
    let n = a.len().min(b.len());
    let end = |s: &[u8], m| s.get(n).copied().unwrap_or(if m == DIRECTORY { b'/' } else { 0 });
    a.get(..n).cmp(&b.get(..n)).then_with(|| end(a, am).cmp(&end(b, bm)))
}
fn bad() -> Error {
    Error::corrupt("malformed tree")
}
fn valid(name: &[u8]) -> bool {
    !matches!(name, b"" | b"." | b"..")
        && !name.eq_ignore_ascii_case(b".git")
        && memchr::memchr2(0, b'/', name).is_none()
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
pub struct TreeIter<'a, H: HashKind> {
    data: &'a [u8],
    previous: Option<TreeEntry<'a, H>>,
    display_duplicates: bool,
}
impl<'a, H: HashKind> TreeIter<'a, H> {
    pub fn new(data: &'a [u8]) -> Self {
        Self { data, previous: None, display_duplicates: false }
    }
    /// Number of unread bytes, for walkers suspending a parent tree.
    pub fn remaining(&self) -> usize {
        self.data.len()
    }
    fn parse(&mut self) -> Result<TreeEntry<'a, H>> {
        // Even the shortest mode, space and NUL must precede the raw ID.
        if self.data.len().saturating_sub(H::LEN) < 3 {
            return Err(Error::corrupt("too-short tree object"));
        }
        let (head, tail) = self.data.split_at_checked(memchr::memchr(0, self.data).ok_or_else(bad)?).ok_or_else(bad)?;
        let (digits, rest) = head.split_at_checked(memchr::memchr(b' ', head).ok_or_else(bad)?).ok_or_else(bad)?;
        let name = rest.get(1..).ok_or_else(bad)?;
        if !valid(name) {
            return Err(bad());
        }
        let raw = digits
            .iter()
            .try_fold(0u32, |v, &c| match c {
                b'0'..=b'7' => v.checked_mul(8)?.checked_add(u32::from(c - b'0')),
                _ => None,
            })
            .ok_or_else(bad)?;
        let mode = match raw & 0o170000 {
            DIRECTORY => DIRECTORY,
            0o120000 => 0o120000,
            0o160000 => 0o160000,
            0o100000 if raw & 0o100 != 0 => 0o100755,
            0o100000 => 0o100644,
            _ => return Err(bad()),
        };
        if self.previous.is_some_and(|e| match base_name_compare(e.name, e.item.mode, name, mode) {
            Ordering::Greater => true,
            Ordering::Equal => !self.display_duplicates,
            Ordering::Less => false,
        }) {
            return Err(bad());
        }
        let (oid, next) = tail.get(1..).and_then(|s| s.split_at_checked(H::LEN)).ok_or_else(bad)?;
        let id = Id::from_bytes(oid).ok_or_else(bad)?;
        self.data = next;
        let entry = TreeEntry { name, item: Item { mode, id } };
        self.previous = Some(entry);
        Ok(entry)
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
