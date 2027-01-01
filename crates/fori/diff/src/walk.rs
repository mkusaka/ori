use super::{Change, DIRECTORY, ReadTrees, TreeEntry, TreeIter, bad, base_name_compare};
use fori_core::{Error, HashKind, Id, Result};
use std::cmp::Ordering;

#[cfg(test)]
mod resume_tests;
#[cfg(test)]
thread_local! {
    pub(super) static PARSES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

pub(super) const DEFAULT_DEPTH: usize = 2048;

/// Reuse allocations across comparisons without retaining decoded entries or proofs.
#[derive(Default)]
pub struct TreeDiff {
    path: Vec<u8>,
    pool: Vec<Buffers>,
    stack: Vec<Frame>,
}

impl TreeDiff {
    pub fn compare<H: HashKind>(
        &mut self,
        store: &impl ReadTrees<H>,
        old: Option<Id<H>>,
        new: Option<Id<H>>,
        mut emit: impl FnMut(Change<'_, H>) -> Result<()>,
    ) -> Result<()> {
        self.path.clear();
        let result = walk_selected(
            store,
            (old, new),
            &mut self.path,
            &mut emit,
            DEFAULT_DEPTH,
            &mut self.pool,
            &mut self.stack,
            &|_| true,
            false,
        );
        self.stack.clear();
        self.pool.retain(|(a, b)| a.capacity().max(b.capacity()) <= 128 * 1024);
        self.pool.truncate(32);
        result
    }
}

pub fn tree_to_tree<H: HashKind>(
    store: &impl ReadTrees<H>,
    old: Option<Id<H>>,
    new: Option<Id<H>>,
    emit: impl FnMut(Change<'_, H>) -> Result<()>,
) -> Result<()> {
    tree_to_tree_with_limit(store, old, new, DEFAULT_DEPTH, emit)
}

/// The root is at depth zero. An unchanged subtree costs neither a read
/// nor a level of the configured core.maxTreeDepth budget.
pub fn tree_to_tree_with_limit<H: HashKind>(
    store: &impl ReadTrees<H>,
    old: Option<Id<H>>,
    new: Option<Id<H>>,
    max_depth: usize,
    mut emit: impl FnMut(Change<'_, H>) -> Result<()>,
) -> Result<()> {
    walk(store, old, new, &mut Vec::new(), &mut emit, max_depth, &mut Vec::new())
}

/// Emit changed directories before their children, in tree order (`diff-tree -t`).
pub fn tree_to_tree_with_directories<H: HashKind>(
    store: &impl ReadTrees<H>,
    old: Option<Id<H>>,
    new: Option<Id<H>>,
    max_depth: usize,
    mut emit: impl FnMut(Change<'_, H>) -> Result<()>,
) -> Result<()> {
    walk_selected(
        store,
        (old, new),
        &mut Vec::new(),
        &mut emit,
        max_depth,
        &mut Vec::new(),
        &mut Vec::new(),
        &|_| true,
        true,
    )
}

/// Emit a changed directory as one entry when the caller stops descent.
/// The repository depth limit still guards every tree actually read.
pub fn tree_to_tree_bounded<H: HashKind>(
    store: &impl ReadTrees<H>,
    old: Option<Id<H>>,
    new: Option<Id<H>>,
    max_depth: usize,
    descend: impl Fn(&[u8]) -> bool,
    mut emit: impl FnMut(Change<'_, H>) -> Result<()>,
) -> Result<()> {
    walk_selected(
        store,
        (old, new),
        &mut Vec::new(),
        &mut emit,
        max_depth,
        &mut Vec::new(),
        &mut Vec::new(),
        &descend,
        false,
    )
}

pub(super) type Buffers = (Vec<u8>, Vec<u8>);

struct Frame {
    buffers: Buffers,
    left: Cursor,
    right: Cursor,
    base: usize,
}

type Pair<H> = (Option<Id<H>>, Option<Id<H>>);

impl Frame {
    fn load<H: HashKind>(
        store: &impl ReadTrees<H>,
        (old, new): Pair<H>,
        base: usize,
        mut buffers: Buffers,
    ) -> Result<Self> {
        let (left, right) = &mut buffers;
        left.clear();
        right.clear();
        if let Some(id) = old {
            store.read_tree(id, left)?;
        }
        if let Some(id) = new {
            store.read_tree(id, right)?;
        }
        Ok(Self { left: Cursor::new(left), right: Cursor::new(right), buffers, base })
    }

    fn visit<H: HashKind>(
        &mut self,
        path: &mut Vec<u8>,
        emit: &mut dyn FnMut(Change<'_, H>) -> Result<()>,
        display_duplicates: bool,
        visit_equal: bool,
        show_directories: bool,
        descend: &dyn Fn(&[u8]) -> bool,
    ) -> Result<Option<Pair<H>>> {
        let mut left = self.left.resume(&self.buffers.0, display_duplicates)?;
        let mut right = self.right.resume(&self.buffers.1, display_duplicates)?;
        loop {
            if !visit_equal && left.head.is_some() && left.head == right.head {
                left.skip_equal(&mut right)?;
            }
            let order = match (left.head, right.head) {
                (None, None) => return Ok(None),
                (None, _) => Ordering::Greater,
                (_, None) => Ordering::Less,
                (Some(x), Some(y)) => base_name_compare(x.name, x.item.mode, y.name, y.item.mode),
            };
            let before = if order != Ordering::Greater { left.take()? } else { None };
            let after = if order != Ordering::Less { right.take()? } else { None };
            if before == after && (!visit_equal || before.is_some_and(|e| e.item.mode == DIRECTORY)) {
                continue;
            }
            let entry = before.or(after).ok_or_else(bad)?;
            path.truncate(self.base);
            path.extend_from_slice(entry.name);
            let visit = entry.item.mode == DIRECTORY && descend(path);
            if !visit || show_directories {
                emit(Change { unmerged: false, path, before: before.map(|e| e.item), after: after.map(|e| e.item) })?;
            }
            if visit {
                self.left = left.suspend();
                self.right = right.suspend();
                path.push(b'/');
                return Ok(Some((before.map(|e| e.item.id), after.map(|e| e.item.id))));
            }
        }
    }
}

// The frame owns immutable buffers across descent. Save the checked
// lookahead by length, not by reference or a second copy of its ID.
struct Cursor {
    remaining: usize,
    name_len: usize,
    mode: u32,
}

impl Cursor {
    fn new(bytes: &[u8]) -> Self {
        Self { remaining: bytes.len(), name_len: 0, mode: 0 }
    }

    fn resume<'a, H: HashKind>(&self, bytes: &'a [u8], display_duplicates: bool) -> Result<Side<'a, H>> {
        let start = bytes.len().checked_sub(self.remaining).ok_or_else(bad)?;
        let mut iter = TreeIter::new(bytes.get(start..).ok_or_else(bad)?);
        iter.display_duplicates = display_duplicates;
        let head = if self.mode == 0 {
            iter.next().transpose()?
        } else {
            let oid = start.checked_sub(H::LEN).ok_or_else(bad)?;
            let end = oid.checked_sub(1).ok_or_else(bad)?;
            let begin = end.checked_sub(self.name_len).ok_or_else(bad)?;
            let name = bytes.get(begin..end).ok_or_else(bad)?;
            let id = Id::from_bytes(bytes.get(oid..start).ok_or_else(bad)?).ok_or_else(bad)?;
            iter.previous = Some((name, self.mode));
            Some(TreeEntry { name, item: super::Item { mode: self.mode, id } })
        };
        Ok(Side { iter, head })
    }
}

struct Side<'a, H: HashKind> {
    iter: TreeIter<'a, H>,
    head: Option<TreeEntry<'a, H>>,
}
impl<'a, H: HashKind> Side<'a, H> {
    fn suspend(self) -> Cursor {
        let mut cursor = Cursor::new(self.iter.data);
        if let Some(head) = self.head {
            cursor.name_len = head.name.len();
            cursor.mode = head.item.mode;
        }
        cursor
    }

    // Same checked predecessor on both sides. Check complete wire records
    // on one side without constructing IDs until the streams differ.
    fn skip_equal(&mut self, other: &mut Self) -> Result<()> {
        while !self.iter.data.is_empty() {
            let raw = self.iter.data;
            let (name, mode, oid) = self.iter.wire().ok_or_else(|| self.iter.wire_error())?;
            let size = raw.len() - self.iter.data.len();
            if let Some(rest) = other.iter.data.strip_prefix(&raw[..size]) {
                other.iter.data = rest;
                other.iter.previous = self.iter.previous;
            } else {
                let id = Id::from_bytes(oid).ok_or_else(bad)?;
                self.head = Some(TreeEntry { name, item: super::Item { mode, id } });
                other.take()?;
                return Ok(());
            }
        }
        self.head = None;
        other.take()?;
        Ok(())
    }

    fn take(&mut self) -> Result<Option<TreeEntry<'a, H>>> {
        let head = self.head;
        self.head = self.iter.next().transpose()?;
        Ok(head)
    }
}

pub(super) fn walk<H: HashKind, R: ReadTrees<H>>(
    store: &R,
    old: Option<Id<H>>,
    new: Option<Id<H>>,
    path: &mut Vec<u8>,
    emit: &mut impl FnMut(Change<'_, H>) -> Result<()>,
    max_depth: usize,
    pool: &mut Vec<Buffers>,
) -> Result<()> {
    walk_selected(store, (old, new), path, emit, max_depth, pool, &mut Vec::new(), &|_| true, false)
}

// Callbacks are trait objects: callers add tree sources, not copies of the walk.
#[allow(clippy::too_many_arguments)]
fn walk_selected<H: HashKind, R: ReadTrees<H>>(
    store: &R,
    (old, new): Pair<H>,
    path: &mut Vec<u8>,
    emit: &mut dyn FnMut(Change<'_, H>) -> Result<()>,
    max_depth: usize,
    pool: &mut Vec<Buffers>,
    stack: &mut Vec<Frame>,
    descend: &dyn Fn(&[u8]) -> bool,
    show_directories: bool,
) -> Result<()> {
    if old == new && (old.is_none() || !path.is_empty() || !store.visit_equal_leaves()) {
        return Ok(());
    }
    let limit = || Error::invalid("exceeded maximum allowed tree depth");
    // A sparse-index comparison may start below the root.
    let prefix = path.len();
    let remaining = max_depth.checked_sub(memchr::memchr_iter(b'/', path).count()).ok_or_else(limit)?;
    let mut next = Some((old, new));
    loop {
        if let Some(pair) = next.take() {
            if stack.len() > remaining {
                return Err(limit());
            }
            stack.push(Frame::load(store, pair, path.len(), pool.pop().unwrap_or_default())?);
        }
        let Some(frame) = stack.last_mut() else { break };
        next = frame.visit(path, emit, R::DISPLAY_DUPLICATES, store.visit_equal_leaves(), show_directories, descend)?;
        if next.is_none() {
            pool.push(stack.pop().ok_or_else(bad)?.buffers);
        }
    }
    path.truncate(prefix);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Item, append_entry};
    use fori_core::{Reason, Sha1};

    // Each level has a directory followed by a file, so the parent cursor
    // must survive both descent and return. Encode the depth in the tree ID.
    struct Deep;
    fn tree(depth: u32) -> Id<Sha1> {
        let mut raw = [1; 20];
        raw[..4].copy_from_slice(&depth.to_be_bytes());
        Id::from_bytes(&raw).unwrap()
    }
    impl ReadTrees<Sha1> for Deep {
        fn read_tree(&self, id: Id<Sha1>, out: &mut Vec<u8>) -> Result<()> {
            let n = u32::from_be_bytes(*id.as_bytes().first_chunk().ok_or_else(bad)?);
            if n > 0 {
                let item = Item { mode: DIRECTORY, id: tree(n - 1) };
                append_entry(out, TreeEntry { item, name: b"a" })?;
            }
            append_entry(out, TreeEntry { item: Item { mode: 0o100644, id }, name: b"z" })
        }
    }
    #[test]
    fn identical_wire_run_is_parsed_once_but_still_checks_order() -> Result<()> {
        struct Flat(bool);
        impl ReadTrees<Sha1> for Flat {
            fn read_tree(&self, id: Id<Sha1>, out: &mut Vec<u8>) -> Result<()> {
                for &n in if self.0 { &[1, 2, 1][..] } else { &[1, 2, 3, 4][..] } {
                    let item = Item { mode: 0o100644, id: if n == 4 { id } else { tree(0) } };
                    append_entry(out, TreeEntry { item, name: &[b'a' + n] })?;
                }
                Ok(())
            }
        }
        super::PARSES.set(0);
        let mut changed = Vec::new();
        tree_to_tree(&Flat(false), Some(tree(1)), Some(tree(2)), |c| {
            changed.push(c.path.to_vec());
            Ok(())
        })?;
        assert_eq!(changed, [b"e"]);
        assert_eq!(super::PARSES.get(), 6);
        assert!(tree_to_tree(&Flat(true), Some(tree(1)), Some(tree(2)), |_| Ok(())).is_err());
        Ok(())
    }

    #[test]
    fn directories_precede_their_children() -> Result<()> {
        let mut names = Vec::new();
        tree_to_tree_with_directories(&Deep, None, Some(tree(1)), 1, |c| {
            names.push(c.path.to_vec());
            Ok(())
        })?;
        assert_eq!(names, [b"a".as_slice(), b"a/z", b"z"]);
        Ok(())
    }
    #[test]
    fn inclusive_depth_and_sibling_order() -> Result<()> {
        for depth in [0, 50, 128, 2048, 4100] {
            let mut expected = b"a/".repeat(depth);
            expected.push(b'z');
            let mut seen = 0;
            tree_to_tree_with_limit(&Deep, None, Some(tree(depth as u32)), depth, |c| {
                assert_eq!(c.path, &expected[seen * 2..]);
                seen += 1;
                Ok(())
            })?;
            assert_eq!(seen, depth + 1);
            let err = tree_to_tree_with_limit(&Deep, Some(tree(depth as u32 + 1)), None, depth, |_| {
                panic!("tree past limit must not emit a file")
            })
            .unwrap_err();
            assert!(matches!(err.reason(), Reason::Invalid(_)));
            assert_eq!(err.to_string(), "exceeded maximum allowed tree depth");
        }
        assert!(tree_to_tree(&Deep, None, Some(tree(2048)), |_| Ok(())).is_ok());
        assert!(tree_to_tree(&Deep, None, Some(tree(2049)), |_| Ok(())).is_err());
        Ok(())
    }
    #[test]
    fn repeated_paths_are_display_only() -> Result<()> {
        struct Repeated<const DISPLAY: bool>;
        impl<const DISPLAY: bool> ReadTrees<Sha1> for Repeated<DISPLAY> {
            const DISPLAY_DUPLICATES: bool = DISPLAY;
            fn read_tree(&self, id: Id<Sha1>, out: &mut Vec<u8>) -> Result<()> {
                for _ in 0..2 {
                    append_entry(out, TreeEntry { item: Item { mode: 0o100644, id }, name: b"same" })?;
                }
                Ok(())
            }
        }
        assert!(tree_to_tree(&Repeated::<false>, None, Some(tree(1)), |_| Ok(())).is_err());
        let mut count = 0;
        tree_to_tree(&Repeated::<true>, None, Some(tree(1)), |change| {
            assert_eq!(change.path, b"same");
            count += 1;
            Ok(())
        })?;
        assert_eq!(count, 2);
        Ok(())
    }

    #[test]
    fn sortedness_is_checked_across_directory_descent() {
        struct BadOrder;
        impl ReadTrees<Sha1> for BadOrder {
            fn read_tree(&self, id: Id<Sha1>, out: &mut Vec<u8>) -> Result<()> {
                if id == tree(1) {
                    let item = Item { mode: DIRECTORY, id: tree(0) };
                    append_entry(out, TreeEntry { item, name: b"z" })?;
                    append_entry(out, TreeEntry { item, name: b"a" })?;
                }
                Ok(())
            }
        }
        assert!(tree_to_tree(&BadOrder, None, Some(tree(1)), |_| Ok(())).is_err());
    }
}
