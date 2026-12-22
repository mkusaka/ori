//! Generic reference iterator infrastructure. Ported from refs/iterator.c.

use super::{RefWorktreeType, Reference, parse_worktree_ref};
use std::cmp::Ordering;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum IterStatus {
    /// The iterator reflects the new current entry.
    Ok,
    /// The iterator is exhausted.
    Done,
    /// The iteration has been aborted.
    Error,
}

/// Behave as if a new iterator was created with the given name as prefix.
pub const REF_ITERATOR_SEEK_SET_PREFIX: u32 = 1 << 0;

/// An iterator over references. A fresh one must be advanced to reach its
/// first entry.
pub trait RefIterator {
    fn advance(&mut self) -> IterStatus;
    /// Seeks to the first reference that matches `refname`; the next `advance`
    /// yields it. Any prefix is unset unless `REF_ITERATOR_SEEK_SET_PREFIX` is
    /// given. Returns false on failure.
    fn seek(&mut self, refname: &[u8], flags: u32) -> bool;
    /// The current entry; valid after `advance` returned `Ok`.
    fn current(&self) -> Reference<'_>;
    fn is_empty_iterator(&self) -> bool {
        false
    }
}

struct EmptyRefIterator;

impl RefIterator for EmptyRefIterator {
    fn advance(&mut self) -> IterStatus {
        IterStatus::Done
    }

    fn seek(&mut self, _refname: &[u8], _flags: u32) -> bool {
        true
    }

    fn current(&self) -> Reference<'_> {
        BUG!("an empty iterator has no current entry")
    }

    fn is_empty_iterator(&self) -> bool {
        true
    }
}

pub(crate) fn empty_ref_iterator_begin() -> Box<dyn RefIterator> {
    Box::new(EmptyRefIterator)
}

/// `enum iterator_selection`: how a merge interleaves its two iterators.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum IteratorSelection {
    /// End the iteration without an error.
    Done,
    Select0,
    /// Yield the value from iter0 and discard the one from iter1.
    Select0Skip1,
    Select1,
    /// Discard the value from iter1 without yielding anything this round.
    Skip1,
}

/// Must not advance the iterators; `None` means that one is exhausted.
pub(crate) type RefIteratorSelectFn = fn(Option<&Reference<'_>>, Option<&Reference<'_>>) -> IteratorSelection;

/// Merges worktree and common references. Per-worktree references of the common
/// iterator are ignored; worktree references override common ones.
pub(crate) fn ref_iterator_select(
    worktree: Option<&Reference<'_>>,
    common: Option<&Reference<'_>>,
) -> IteratorSelection {
    let Some(common) = common else {
        return if worktree.is_some() { IteratorSelection::Select0 } else { IteratorSelection::Done };
    };
    if let Some(worktree) = worktree {
        match worktree.name.cmp(common.name) {
            Ordering::Less => return IteratorSelection::Select0,
            Ordering::Equal => return IteratorSelection::Select0Skip1,
            Ordering::Greater => {}
        }
    }
    // The next reference is a common one. A per-worktree one belongs to the
    // main worktree, not ours.
    if parse_worktree_ref(common.name).0 == RefWorktreeType::Shared {
        IteratorSelection::Select1
    } else {
        IteratorSelection::Skip1
    }
}

struct MergeRefIterator {
    iters: [Box<dyn RefIterator>; 2],
    live: [bool; 2],
    select: RefIteratorSelectFn,
    /// The iterator supplying the current value; none before `advance`.
    current: Option<usize>,
}

impl MergeRefIterator {
    fn advance_sub(&mut self, i: usize) -> bool {
        let ok = self.iters[i].advance();
        self.live[i] = ok == IterStatus::Ok;
        ok != IterStatus::Error
    }
}

impl RefIterator for MergeRefIterator {
    fn advance(&mut self) -> IterStatus {
        let ok = match self.current {
            None => self.advance_sub(0) && self.advance_sub(1),
            // Advance past the just-used entry.
            Some(i) => self.advance_sub(i),
        };
        if !ok {
            return IterStatus::Error;
        }
        // Loop until we find an entry that we can yield.
        loop {
            let selection = {
                let refs = [0, 1].map(|i| self.live[i].then(|| self.iters[i].current()));
                (self.select)(refs[0].as_ref(), refs[1].as_ref())
            };
            let (current, skip, yield_) = match selection {
                IteratorSelection::Done => return IterStatus::Done,
                IteratorSelection::Select0 => (0, None, true),
                IteratorSelection::Select0Skip1 => (0, Some(1), true),
                IteratorSelection::Select1 => (1, None, true),
                IteratorSelection::Skip1 => (0, Some(1), false),
            };
            self.current = Some(current);
            if let Some(secondary) = skip
                && !self.advance_sub(secondary)
            {
                return IterStatus::Error;
            }
            if yield_ {
                return IterStatus::Ok;
            }
        }
    }

    fn seek(&mut self, refname: &[u8], flags: u32) -> bool {
        self.current = None;
        self.live = [true; 2];
        self.iters.iter_mut().all(|i| i.seek(refname, flags))
    }

    fn current(&self) -> Reference<'_> {
        self.iters[self.current.unwrap_or(0)].current()
    }
}

pub(crate) fn merge_ref_iterator_begin(
    iter0: Box<dyn RefIterator>,
    iter1: Box<dyn RefIterator>,
    select: RefIteratorSelectFn,
) -> Box<dyn RefIterator> {
    Box::new(MergeRefIterator { iters: [iter0, iter1], live: [true; 2], select, current: None })
}

fn overlay_iterator_select(front: Option<&Reference<'_>>, back: Option<&Reference<'_>>) -> IteratorSelection {
    match (front, back) {
        (None, None) => IteratorSelection::Done,
        (Some(_), None) => IteratorSelection::Select0,
        (None, Some(_)) => IteratorSelection::Select1,
        (Some(front), Some(back)) => match front.name.cmp(back.name) {
            Ordering::Less => IteratorSelection::Select0,
            Ordering::Greater => IteratorSelection::Select1,
            Ordering::Equal => IteratorSelection::Select0Skip1,
        },
    }
}

/// The union of the entries of both iterators, which must be ordered by name.
/// `front` hides entries of `back`, like loose references do packed ones.
pub(crate) fn overlay_ref_iterator_begin(
    front: Box<dyn RefIterator>,
    back: Box<dyn RefIterator>,
) -> Box<dyn RefIterator> {
    if front.is_empty_iterator() {
        back
    } else if back.is_empty_iterator() {
        front
    } else {
        merge_ref_iterator_begin(front, back, overlay_iterator_select)
    }
}

struct PrefixRefIterator {
    iter0: Box<dyn RefIterator>,
    prefix: Vec<u8>,
    trim: usize,
}

impl RefIterator for PrefixRefIterator {
    fn advance(&mut self) -> IterStatus {
        loop {
            let ok = self.iter0.advance();
            if ok != IterStatus::Ok {
                return ok;
            }
            let name = self.iter0.current().name;
            let head = &name[..name.len().min(self.prefix.len())];
            match head.cmp(&self.prefix) {
                Ordering::Less => continue,
                // The source is ordered, so nothing else can match.
                Ordering::Greater => return IterStatus::Done,
                Ordering::Equal => {}
            }
            // It is nonsense to trim off characters that have not been checked
            // with a prefix check.
            if self.trim > 0 && name.len() <= self.trim {
                BUG!("attempt to trim too many characters");
            }
            return IterStatus::Ok;
        }
    }

    fn seek(&mut self, refname: &[u8], flags: u32) -> bool {
        if flags & REF_ITERATOR_SEEK_SET_PREFIX != 0 {
            self.prefix = refname.to_vec();
        }
        self.iter0.seek(refname, flags)
    }

    fn current(&self) -> Reference<'_> {
        let r = self.iter0.current();
        Reference { name: &r.name[self.trim..], ..r }
    }
}

/// Only lets through references whose names start with `prefix`, and removes
/// the first `trim` bytes of the names.
pub(crate) fn prefix_ref_iterator_begin(
    iter0: Box<dyn RefIterator>,
    prefix: &[u8],
    trim: usize,
) -> Box<dyn RefIterator> {
    if prefix.is_empty() && trim == 0 {
        return iter0;
    }
    Box::new(PrefixRefIterator { iter0, prefix: prefix.to_vec(), trim })
}

/// Calls `f` for each reference until it returns nonzero, which is returned.
pub(crate) fn do_for_each_ref_iterator(
    mut iter: Box<dyn RefIterator>,
    f: &mut dyn FnMut(&Reference<'_>) -> i32,
) -> i32 {
    loop {
        match iter.advance() {
            IterStatus::Ok => {
                let ret = f(&iter.current());
                if ret != 0 {
                    return ret;
                }
            }
            IterStatus::Done => return 0,
            IterStatus::Error => return -1,
        }
    }
}
