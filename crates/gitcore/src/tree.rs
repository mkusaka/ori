//! Trees. Ported from tree.c.

use crate::alloc::TreeRef;
use crate::commit::lookup_commit;
use crate::hash::ObjectId;
use crate::object::{Object, ObjectType, s_isdir};
use crate::object_name::repo_peel_to_type;
use crate::pathspec::Pathspec;
use crate::repository::Repository;
use crate::tree_walk::{Interesting, TreeDesc, tree_entry_interesting};
use crate::usage::b;
use std::cell::RefCell;
use std::cmp::Ordering;
use std::rc::Rc;

#[repr(C)]
pub struct Tree {
    pub object: Object,
    pub(crate) body: TreeBody,
}

#[derive(Default)]
pub struct TreeBody {
    buffer: RefCell<Option<Rc<Vec<u8>>>>,
}

impl Tree {
    /// `tree->buffer`; stays valid after [`TreeRef::free_buffer`].
    pub fn buffer(&self) -> Option<Rc<Vec<u8>>> {
        self.body.buffer.borrow().clone()
    }

    pub fn set_buffer(&self, buffer: Option<Rc<Vec<u8>>>) {
        *self.body.buffer.borrow_mut() = buffer;
    }
}

pub fn lookup_tree(r: &'static Repository, oid: &ObjectId) -> Option<TreeRef> {
    match r.lookup_object(oid) {
        None => Some(r.parsed_objects.create(|a| a.alloc_tree_node(oid).obj()).as_tree().expect("new tree")),
        Some(obj) => obj.as_type(ObjectType::Tree, false)?.as_tree(),
    }
}

impl TreeRef {
    /// `parse_tree_buffer()`; takes the buffer over unless already parsed.
    pub fn parse_buffer(self, buffer: Vec<u8>) -> i32 {
        if self.object.parsed() {
            return 0;
        }
        self.object.set_parsed(true);
        self.set_buffer(Some(Rc::new(buffer)));
        0
    }

    /// `free_tree_buffer()`
    pub fn free_buffer(self) {
        self.set_buffer(None);
        self.object.set_parsed(false);
    }

    /// `repo_parse_tree_gently()`
    pub fn parse_gently(self, r: &'static Repository, quiet_on_missing: bool) -> i32 {
        if self.object.parsed() {
            return 0;
        }
        match r.objects().read_object(&self.object.oid) {
            None if quiet_on_missing => -1,
            None => error!("Could not read {}", self.object.oid),
            Some((ObjectType::Tree, buffer)) => self.parse_buffer(buffer),
            Some(_) => error!("Object {} not a tree", self.object.oid),
        }
    }

    /// `repo_parse_tree()`
    pub fn parse(self, r: &'static Repository) -> i32 {
        self.parse_gently(r, false)
    }
}

/// `repo_parse_tree_indirect()`: parses and returns the tree in the given
/// object, chasing tags and commits.
pub fn parse_tree_indirect(r: &'static Repository, oid: &ObjectId) -> Option<TreeRef> {
    repo_peel_to_type(r, None, r.parse_object(oid), ObjectType::Tree)?.as_tree()
}

/// What to do after an entry was visited by [`read_tree`].
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ReadTree {
    Continue,
    /// Visit the entries of the subtree or submodule; `READ_TREE_RECURSIVE`.
    Recurse,
    Stop,
}

/// `read_tree_fn_t`: called with the name of the entry, the directory (with a
/// trailing slash unless empty), the base name and the mode. `base` must be left
/// as it was.
pub type ReadTreeFn<'a> = dyn FnMut(&ObjectId, &mut Vec<u8>, &[u8], u32) -> ReadTree + 'a;

/// `read_tree_at()`: 0, or -1 after an error or [`ReadTree::Stop`].
pub fn read_tree_at(
    r: &'static Repository,
    tree: TreeRef,
    base: &mut Vec<u8>,
    depth: i32,
    pathspec: &Pathspec,
    f: &mut ReadTreeFn<'_>,
) -> i32 {
    if depth > r.settings().max_allowed_tree_depth {
        return error!(raw "exceeded maximum allowed tree depth");
    }
    if tree.parse(r) != 0 {
        return -1;
    }
    let buffer = tree.buffer().unwrap_or_default();
    let oldlen = base.len();
    let mut interesting = Interesting::EntryNot;
    let mut desc = TreeDesc::new(tree.object.oid.algo(), &buffer);
    while let Some(entry) = desc.next_entry() {
        if interesting != Interesting::AllEntries {
            interesting = tree_entry_interesting(r, &entry, base, pathspec);
            match interesting {
                Interesting::AllEntriesNot => break,
                Interesting::EntryNot => continue,
                _ => {}
            }
        }
        match f(&entry.oid, base, entry.path, entry.mode) {
            ReadTree::Continue => continue,
            ReadTree::Recurse => {}
            ReadTree::Stop => return -1,
        }
        let oid = match ObjectType::from_mode(entry.mode) {
            ObjectType::Tree => entry.oid,
            ObjectType::Commit => {
                let Some(commit) = lookup_commit(r, &entry.oid) else {
                    die!("Commit {} in submodule path {}{} not found", entry.oid, b(base), b(entry.path));
                };
                if commit.parse(r) != 0 {
                    die!("Invalid commit {} in submodule path {}{}", entry.oid, b(base), b(entry.path));
                }
                commit.tree_oid(r).unwrap_or_else(|| die!("unable to read the tree of commit {}", entry.oid))
            }
            _ => continue,
        };
        base.extend_from_slice(entry.path);
        base.push(b'/');
        let ret = lookup_tree(r, &oid).map_or(-1, |tree| read_tree_at(r, tree, base, depth + 1, pathspec, f));
        base.truncate(oldlen);
        if ret != 0 {
            return -1;
        }
        // Upstream reuses the variable for the result of the recursion.
        interesting = Interesting::EntryNot;
    }
    0
}

/// `read_tree()`: visits the entries that match `pathspec`.
pub fn read_tree(r: &'static Repository, tree: TreeRef, pathspec: &Pathspec, f: &mut ReadTreeFn<'_>) -> i32 {
    read_tree_at(r, tree, &mut Vec::new(), 0, pathspec, f)
}

/// The byte after the common part of two names: a directory sorts as if its name
/// ended in a slash.
fn next_byte(name: &[u8], len: usize, mode: u32) -> u8 {
    match name.get(len) {
        Some(&c) => c,
        None if s_isdir(mode) => b'/',
        None => 0,
    }
}

/// `base_name_compare()`: the order of entries in a tree.
pub fn base_name_compare(name1: &[u8], mode1: u32, name2: &[u8], mode2: u32) -> Ordering {
    let len = name1.len().min(name2.len());
    let cmp = name1[..len].cmp(&name2[..len]);
    cmp.then_with(|| next_byte(name1, len, mode1).cmp(&next_byte(name2, len, mode2)))
}

/// `df_name_compare()` is identical to `base_name_compare()`, except it
/// compares conflicting directory/file entries as equal. Note that
/// while a directory name compares as equal to a regular file, they
/// then individually compare _differently_ to a filename that has
/// a dot after the basename (because `'\0' < '.' < '/'`).
///
/// This is used by routines that want to traverse the git namespace
/// but then handle conflicting entries together when possible.
pub fn df_name_compare(name1: &[u8], mode1: u32, name2: &[u8], mode2: u32) -> Ordering {
    let len = name1.len().min(name2.len());
    name1[..len].cmp(&name2[..len]).then_with(|| {
        // Directories and files compare equal (same length, same name)
        if name1.len() == name2.len() {
            return Ordering::Equal;
        }
        match (next_byte(name1, len, mode1), next_byte(name2, len, mode2)) {
            (b'/', 0) | (0, b'/') => Ordering::Equal,
            (c1, c2) => c1.cmp(&c2),
        }
    })
}

/// `name_compare()`: the plain order of names, as in the index.
pub fn name_compare(name1: &[u8], name2: &[u8]) -> Ordering {
    name1.cmp(name2)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::object::{S_IFDIR, S_IFREG};

    #[test]
    fn orders_of_names() {
        let base = |a: &str, am, b: &str, bm| base_name_compare(a.as_bytes(), am, b.as_bytes(), bm);
        let df = |a: &str, am, b: &str, bm| df_name_compare(a.as_bytes(), am, b.as_bytes(), bm);
        assert_eq!(base("t", S_IFREG, "t.c", S_IFREG), Ordering::Less);
        assert_eq!(base("t", S_IFDIR, "t.c", S_IFREG), Ordering::Greater);
        assert_eq!(base("t", S_IFDIR, "t", S_IFREG), Ordering::Greater);
        assert_eq!(base("t", S_IFDIR, "t=", S_IFREG), Ordering::Less);
        assert_eq!(df("t", S_IFDIR, "t", S_IFREG), Ordering::Equal);
        assert_eq!(df("t", S_IFDIR, "t/x", S_IFREG), Ordering::Equal);
        assert_eq!(df("t", S_IFREG, "t/x", S_IFREG), Ordering::Equal);
        assert_eq!(df("t", S_IFDIR, "t.c", S_IFREG), Ordering::Greater);
        assert_eq!(df("t", S_IFREG, "t.c", S_IFREG), Ordering::Less);
    }
}
