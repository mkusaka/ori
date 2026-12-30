use super::{Change, DIRECTORY, ReadTrees, TreeEntry, TreeIter, bad, base_name_compare};
use fori_core::{Error, HashKind, Id, Result};
use std::cmp::Ordering;

pub(super) const DEFAULT_DEPTH: usize = 2048;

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
    walk_selected::<_, _, true>(store, (old, new), &mut Vec::new(), &mut emit, max_depth, &mut Vec::new(), |_| true)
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
    walk_selected::<_, _, false>(store, (old, new), &mut Vec::new(), &mut emit, max_depth, &mut Vec::new(), descend)
}

pub(super) type Buffers = (Vec<u8>, Vec<u8>);

struct Frame {
    buffers: Buffers,
    left: usize,
    right: usize,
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
        Ok(Self { left: left.len(), right: right.len(), buffers, base })
    }

    // Keep iterators borrowed only until descent. The offsets refer to the
    // next unconsumed entries, already checked against their predecessors.
    fn visit<H: HashKind>(
        &mut self,
        path: &mut Vec<u8>,
        emit: &mut impl FnMut(Change<'_, H>) -> Result<()>,
        display_duplicates: bool,
        visit_equal: bool,
        show_directories: bool,
        descend: &impl Fn(&[u8]) -> bool,
    ) -> Result<Option<Pair<H>>> {
        let mut left = Side::resume(&self.buffers.0, &mut self.left, display_duplicates)?;
        let mut right = Side::resume(&self.buffers.1, &mut self.right, display_duplicates)?;
        loop {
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
                path.push(b'/');
                return Ok(Some((before.map(|e| e.item.id), after.map(|e| e.item.id))));
            }
        }
    }
}

struct Side<'a, H: HashKind> {
    iter: TreeIter<'a, H>,
    head: Option<TreeEntry<'a, H>>,
    remaining: &'a mut usize,
}
impl<'a, H: HashKind> Side<'a, H> {
    fn resume(bytes: &'a [u8], remaining: &'a mut usize, display_duplicates: bool) -> Result<Self> {
        let start = bytes.len().checked_sub(*remaining).ok_or_else(bad)?;
        let mut iter = TreeIter::new(bytes.get(start..).ok_or_else(bad)?);
        iter.display_duplicates = display_duplicates;
        let head = iter.next().transpose()?;
        Ok(Self { iter, head, remaining })
    }
    fn take(&mut self) -> Result<Option<TreeEntry<'a, H>>> {
        let head = self.head;
        *self.remaining = self.iter.data.len();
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
    walk_selected::<_, _, false>(store, (old, new), path, emit, max_depth, pool, |_| true)
}

fn walk_selected<H: HashKind, R: ReadTrees<H>, const DIRECTORIES: bool>(
    store: &R,
    (old, new): Pair<H>,
    path: &mut Vec<u8>,
    emit: &mut impl FnMut(Change<'_, H>) -> Result<()>,
    max_depth: usize,
    pool: &mut Vec<Buffers>,
    descend: impl Fn(&[u8]) -> bool,
) -> Result<()> {
    if old == new && (old.is_none() || !path.is_empty() || !store.visit_equal_leaves()) {
        return Ok(());
    }
    let limit = || Error::invalid("exceeded maximum allowed tree depth");
    // A sparse-index comparison may start below the root.
    let prefix = path.len();
    let remaining = max_depth.checked_sub(memchr::memchr_iter(b'/', path).count()).ok_or_else(limit)?;
    let mut stack = Vec::new();
    let mut next = Some((old, new));
    loop {
        if let Some(pair) = next.take() {
            if stack.len() > remaining {
                return Err(limit());
            }
            stack.push(Frame::load(store, pair, path.len(), pool.pop().unwrap_or_default())?);
        }
        let Some(frame) = stack.last_mut() else { break };
        next = frame.visit(path, emit, R::DISPLAY_DUPLICATES, store.visit_equal_leaves(), DIRECTORIES, &descend)?;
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
