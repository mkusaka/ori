//! Skips commits in an effort to converge faster. Ported from
//! negotiator/skipping.c.

use super::{COMMON, POPPED, SEEN, clear_marks};
use crate::alloc::CommitRef;
use crate::commit::{compare_commits_by_commit_date, list_iter};
use crate::fetch_negotiator::FetchNegotiator;
use crate::hash::ObjectId;
use crate::prio_queue::PrioQueue;
use crate::repository::Repository;
use std::cell::Cell;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};

/// The server has told us that it has this object. We still need to tell the
/// server that we have this object (or one of its descendants), but since we are
/// going to do that, we do not need to tell the server about its ancestors.
const ADVERTISED: u32 = 1 << 3;

static MARKED: AtomicBool = AtomicBool::new(false);

/// An entry in the priority queue.
struct Entry {
    commit: CommitRef,
    // Used only if commit is not COMMON.
    original_ttl: Cell<u16>,
    ttl: Cell<u16>,
}

/// `struct data`
pub struct SkippingNegotiator {
    repo: &'static Repository,
    rev_list: PrioQueue<'static, Rc<Entry>>,
    /// The number of non-COMMON commits in rev_list.
    non_common_revs: i32,
}

impl SkippingNegotiator {
    pub fn new(repo: &'static Repository) -> SkippingNegotiator {
        if MARKED.swap(true, Relaxed) {
            clear_marks(repo, COMMON | ADVERTISED | SEEN | POPPED);
        }
        let compare = |a: &Rc<Entry>, b: &Rc<Entry>| compare_commits_by_commit_date(a.commit, b.commit);
        SkippingNegotiator { repo, rev_list: PrioQueue::new(compare), non_common_revs: 0 }
    }

    fn rev_list_push(&mut self, commit: CommitRef, mark: u32) -> Rc<Entry> {
        commit.obj().set_flags(mark | SEEN);
        let entry = Rc::new(Entry { commit, original_ttl: Cell::new(0), ttl: Cell::new(0) });
        self.rev_list.put(entry.clone());
        if mark & COMMON == 0 {
            self.non_common_revs += 1;
        }
        entry
    }

    /// Mark this SEEN commit and all its parsed SEEN ancestors as COMMON.
    fn mark_common(&mut self, seen_commit: CommitRef) {
        if seen_commit.obj().has(COMMON) {
            return;
        }
        let mut stack = vec![seen_commit];
        seen_commit.obj().set_flags(COMMON);
        while let Some(c) = stack.pop() {
            if !c.obj().has(POPPED) {
                self.non_common_revs -= 1;
            }
            if !c.obj().parsed() {
                continue;
            }
            for parent in list_iter(c.parents()) {
                if parent.obj().has(SEEN) && !parent.obj().has(COMMON) {
                    parent.obj().set_flags(COMMON);
                    stack.push(parent);
                }
            }
        }
    }

    /// Ensure that the priority queue has an entry for to_push, and ensure that the
    /// entry has the correct flags and ttl.
    ///
    /// Returns whether an entry was found or created; it is not if the entry for
    /// this commit had already been popped.
    fn push_parent(&mut self, entry: &Entry, to_push: CommitRef) -> bool {
        let parent_entry = if to_push.obj().has(SEEN) {
            if to_push.obj().has(POPPED) {
                // The entry for this commit has already been popped, due to clock skew.
                // Pretend that this parent does not exist.
                return false;
            }
            // Find the existing entry and use it.
            let existing = self.rev_list.iter().find(|entry| entry.commit == to_push);
            existing.unwrap_or_else(|| BUG!("missing parent in priority queue")).clone()
        } else {
            self.rev_list_push(to_push, 0)
        };

        if entry.commit.obj().flags() & (COMMON | ADVERTISED) != 0 {
            self.mark_common(to_push);
        } else {
            let (original_ttl, ttl) = (entry.original_ttl.get(), entry.ttl.get());
            // As in C, the result is truncated.
            let new_original_ttl = if ttl != 0 { original_ttl } else { (u32::from(original_ttl) * 3 / 2 + 1) as u16 };
            let new_ttl = if ttl != 0 { ttl - 1 } else { new_original_ttl };
            if parent_entry.original_ttl.get() < new_original_ttl {
                parent_entry.original_ttl.set(new_original_ttl);
                parent_entry.ttl.set(new_ttl);
            }
        }
        true
    }
}

impl FetchNegotiator for SkippingNegotiator {
    fn known_common(&mut self, c: CommitRef) {
        if !c.obj().has(SEEN) {
            self.rev_list_push(c, ADVERTISED);
        }
    }

    fn add_tip(&mut self, c: CommitRef) {
        if !c.obj().has(SEEN) {
            self.rev_list_push(c, 0);
        }
    }

    fn next(&mut self) -> Option<ObjectId> {
        loop {
            if self.non_common_revs == 0 {
                return None;
            }
            let entry = self.rev_list.get()?;
            let commit = entry.commit;
            commit.obj().set_flags(POPPED);
            if !commit.obj().has(COMMON) {
                self.non_common_revs -= 1;
            }
            let mut to_send = !commit.obj().has(COMMON) && entry.ttl.get() == 0;

            commit.parse(self.repo);
            let mut parent_pushed = false;
            for parent in list_iter(commit.parents()) {
                parent_pushed |= self.push_parent(&entry, parent);
            }
            // If this commit has no parents, or all of its parents have already been
            // popped (due to clock skew), send it anyway.
            to_send |= !commit.obj().has(COMMON) && !parent_pushed;
            if to_send {
                return Some(commit.obj().oid);
            }
        }
    }

    fn ack(&mut self, c: CommitRef) -> bool {
        let known_to_be_common = c.obj().has(COMMON);
        if !c.obj().has(SEEN) {
            die!("received ack for commit {} not sent as 'have'", c.obj().oid);
        }
        self.mark_common(c);
        known_to_be_common
    }

    fn have_sent(&mut self, c: CommitRef) {
        if c.parse(self.repo) == 0 {
            self.mark_common(c);
        }
    }
}
