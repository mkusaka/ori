//! Commits. Ported from commit.c; only the representation and the lists so far.

use crate::alloc::{CommitRef, TreeRef};
use crate::commit_slab::CommitSlab;
use crate::hash::ObjectId;
use crate::object::{Object, ObjectType};
use crate::repository::Repository;
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering::Relaxed};

pub const COMMIT_NOT_FROM_GRAPH: u32 = 0xFFFF_FFFF;
pub const GENERATION_NUMBER_INFINITY: u64 = (1 << 63) - 1;
pub const GENERATION_NUMBER_V1_MAX: u64 = 0x3FFF_FFFF;
pub const GENERATION_NUMBER_ZERO: u64 = 0;
pub const GENERATION_NUMBER_V2_OFFSET_MAX: u64 = (1 << 31) - 1;
pub const INFINITE_DEPTH: i32 = 0x7fff_ffff;

#[repr(C)]
pub struct Commit {
    pub object: Object,
    pub(crate) body: CommitBody,
}

pub struct CommitBody {
    index: u32,
    date: Cell<u64>,
    parents: Cell<CommitList>,
    maybe_tree: Cell<Option<TreeRef>>,
}

impl Default for CommitBody {
    fn default() -> Self {
        // Not per repository, as slabs are not either.
        static PARSED_COMMITS_COUNT: AtomicU32 = AtomicU32::new(0);
        CommitBody {
            index: PARSED_COMMITS_COUNT.fetch_add(1, Relaxed),
            date: Cell::new(0),
            parents: Cell::new(None),
            maybe_tree: Cell::new(None),
        }
    }
}

impl Commit {
    /// Index into commit slabs, unique per in-core commit.
    pub fn index(&self) -> u32 {
        self.body.index
    }

    /// The committer date, without any adjustment.
    pub fn date(&self) -> u64 {
        self.body.date.get()
    }

    pub fn set_date(&self, date: u64) {
        self.body.date.set(date);
    }

    pub fn parents(&self) -> CommitList {
        self.body.parents.get()
    }

    /// `&commit->parents`, for code that edits the list in place.
    pub fn parents_cell(&self) -> &Cell<CommitList> {
        &self.body.parents
    }

    pub fn set_parents(&self, parents: CommitList) {
        self.body.parents.set(parents);
    }

    /// `None` if the commit was loaded from the commit-graph; use
    /// `repo_get_commit_tree()` instead.
    pub fn maybe_tree(&self) -> Option<TreeRef> {
        self.body.maybe_tree.get()
    }

    pub fn set_maybe_tree(&self, tree: Option<TreeRef>) {
        self.body.maybe_tree.set(tree);
    }
}

/// `struct commit_list *`: a singly linked list that may share its tail with
/// other lists. Nodes are never returned to the allocator, but [`list_free`] and
/// [`pop_commit`] make them available for new lists, as `free()` does in C.
pub type CommitList = Option<&'static CommitListNode>;

pub struct CommitListNode {
    pub item: Cell<CommitRef>,
    pub next: Cell<CommitList>,
}

thread_local! {
    static FREE_NODES: Cell<CommitList> = const { Cell::new(None) };
    static NEW_NODES: RefCell<Vec<&'static CommitListNode>> = const { RefCell::new(Vec::new()) };
}

fn node(item: CommitRef, next: CommitList) -> &'static CommitListNode {
    if let Some(n) = FREE_NODES.get() {
        FREE_NODES.set(n.next.get());
        n.item.set(item);
        n.next.set(next);
        return n;
    }
    NEW_NODES.with_borrow_mut(|free| {
        if free.is_empty() {
            let slab: Vec<_> =
                (0..1024).map(|_| CommitListNode { item: Cell::new(item), next: Cell::new(None) }).collect();
            free.extend(slab.leak().iter());
        }
        let n = free.pop().expect("nodes were just added");
        n.item.set(item);
        n.next.set(next);
        n
    })
}

fn free_node(n: &'static CommitListNode) {
    n.next.set(FREE_NODES.replace(Some(n)));
}

/// The commits of a list. The list must not be freed while iterating.
pub fn list_iter(list: CommitList) -> impl Iterator<Item = CommitRef> + Clone {
    std::iter::successors(list, |n| n.next.get()).map(|n| n.item.get())
}

/// `commit_list_insert()`: prepends.
pub fn list_insert(item: CommitRef, list: &Cell<CommitList>) {
    list.set(Some(node(item, list.get())));
}

/// `commit_list_append()`: `next` is the end of the list; returns the new end.
pub fn list_append(item: CommitRef, next: &Cell<CommitList>) -> &'static Cell<CommitList> {
    let n = node(item, None);
    next.set(Some(n));
    &n.next
}

pub fn list_contains(item: CommitRef, list: CommitList) -> bool {
    list_iter(list).any(|c| c == item)
}

pub fn list_count(list: CommitList) -> usize {
    list_iter(list).count()
}

pub fn list_from(items: impl IntoIterator<Item = CommitRef>) -> CommitList {
    let head = Cell::new(None);
    let mut tail = None::<&'static Cell<CommitList>>;
    for c in items {
        tail = Some(list_append(c, tail.unwrap_or(&head)));
    }
    head.get()
}

/// `commit_list_copy()`
pub fn list_copy(list: CommitList) -> CommitList {
    list_from(list_iter(list))
}

/// `commit_list_reverse()`: reverses in place.
pub fn list_reverse(mut list: CommitList) -> CommitList {
    let mut next = None;
    while let Some(n) = list {
        list = n.next.replace(next);
        next = Some(n);
    }
    next
}

/// `commit_list_free()`: no other list may still use the nodes.
pub fn list_free(mut list: CommitList) {
    while let Some(n) = list {
        list = n.next.get();
        free_node(n);
    }
}

/// `commit_list_sort_by_date()`: newest first, stable.
pub fn list_sort_by_date(list: &Cell<CommitList>) {
    let mut nodes: Vec<_> = std::iter::successors(list.get(), |n| n.next.get()).collect();
    nodes.sort_by_key(|n| std::cmp::Reverse(n.item.get().date()));
    let mut next = None;
    for n in nodes.into_iter().rev() {
        n.next.set(next);
        next = Some(n);
    }
    list.set(next);
}

/// `commit_list_insert_by_date()`
pub fn list_insert_by_date(item: CommitRef, list: &Cell<CommitList>) {
    let mut pp = list;
    while let Some(p) = pp.get() {
        if p.item.get().date() < item.date() {
            break;
        }
        pp = &p.next;
    }
    list_insert(item, pp);
}

/// `pop_commit()`
pub fn pop_commit(stack: &Cell<CommitList>) -> Option<CommitRef> {
    let top = stack.get()?;
    let item = top.item.get();
    stack.set(top.next.get());
    free_node(top);
    Some(item)
}

pub fn lookup_commit(r: &'static Repository, oid: &ObjectId) -> Option<CommitRef> {
    match r.lookup_object(oid) {
        None => Some(r.parsed_objects.create(|a| a.alloc_commit_node(oid).obj()).as_commit().expect("new commit")),
        Some(obj) => obj.as_type(ObjectType::Commit, false)?.as_commit(),
    }
}

/// Whether to keep the contents of parsed commits; `save_commit_buffer`.
pub static SAVE_COMMIT_BUFFER: AtomicBool = AtomicBool::new(true);

thread_local! {
    static BUFFERS: RefCell<CommitSlab<Option<Rc<Vec<u8>>>>> = const { RefCell::new(CommitSlab::new()) };
}

/// `set_commit_buffer()`
pub fn set_commit_buffer(c: CommitRef, buffer: Option<Rc<Vec<u8>>>) {
    BUFFERS.with_borrow_mut(|s| *s.at(c) = buffer);
}

/// `get_cached_commit_buffer()`
pub fn get_cached_commit_buffer(c: CommitRef) -> Option<Rc<Vec<u8>>> {
    BUFFERS.with_borrow(|s| s.peek(c).cloned().flatten())
}

/// Keeps the contents of a commit that was just parsed, if they are wanted.
pub(crate) fn save_buffer(_r: &'static Repository, c: CommitRef, buffer: Vec<u8>) {
    if SAVE_COMMIT_BUFFER.load(Relaxed) && get_cached_commit_buffer(c).is_none() {
        set_commit_buffer(c, Some(Rc::new(buffer)));
    }
}

impl CommitRef {
    /// `parse_commit_buffer()`
    pub fn parse_buffer(self, _r: &'static Repository, _buffer: &[u8], _check_graph: bool) -> i32 {
        die!("not ported: parsing the commit {}", self.object.oid)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::alloc::AllocState;
    use crate::hash::HashAlgo;

    #[test]
    fn lists() {
        let a = AllocState::default();
        let c: Vec<_> = (0..5).map(|_| a.alloc_commit_node(&HashAlgo::Sha1.null_oid())).collect();
        for (c, date) in c.iter().zip([3, 5, 3, 9, 1]) {
            c.set_date(date);
        }
        let v = |l: CommitList| list_iter(l).collect::<Vec<_>>();
        let list = Cell::new(list_from(c.iter().copied()));
        assert_eq!(v(list.get()), c);
        list_sort_by_date(&list);
        assert_eq!(v(list.get()), [c[3], c[1], c[0], c[2], c[4]]);
        let other = a.alloc_commit_node(&HashAlgo::Sha1.null_oid());
        other.set_date(3);
        list_insert_by_date(other, &list);
        assert_eq!(v(list.get()), [c[3], c[1], c[0], c[2], other, c[4]]);
        assert_eq!(pop_commit(&list), Some(c[3]));
        list.set(list_reverse(list.get()));
        assert_eq!(v(list.get()), [c[4], other, c[2], c[0], c[1]]);
        assert!(list_contains(other, list.get()) && !list_contains(c[3], list.get()));
        let copy = list_copy(list.get());
        list_free(list.take());
        assert_eq!(list_count(copy), 5);
        assert_eq!(v(list_from([c[0]])), [c[0]]);
        assert_eq!(v(copy), [c[4], other, c[2], c[0], c[1]]);
    }
}
