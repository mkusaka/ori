//! Walks over consecutive commits, checking each one. Ported from
//! negotiator/default.c.

use super::{COMMON, POPPED, SEEN, clear_marks};
use crate::alloc::CommitRef;
use crate::commit::{compare_commits_by_commit_date, list_iter};
use crate::fetch_negotiator::FetchNegotiator;
use crate::hash::ObjectId;
use crate::prio_queue::PrioQueue;
use crate::repository::Repository;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};

const COMMON_REF: u32 = 1 << 3;

static MARKED: AtomicBool = AtomicBool::new(false);

/// `struct negotiation_state`
pub struct DefaultNegotiator {
    repo: &'static Repository,
    rev_list: PrioQueue<'static, CommitRef>,
    non_common_revs: i32,
}

impl DefaultNegotiator {
    pub fn new(repo: &'static Repository) -> DefaultNegotiator {
        if MARKED.swap(true, Relaxed) {
            clear_marks(repo, COMMON | COMMON_REF | SEEN | POPPED);
        }
        let rev_list = PrioQueue::new(|a: &CommitRef, b: &CommitRef| compare_commits_by_commit_date(*a, *b));
        DefaultNegotiator { repo, rev_list, non_common_revs: 0 }
    }

    fn rev_list_push(&mut self, commit: CommitRef, mark: u32) {
        if !commit.obj().has(mark) {
            commit.obj().set_flags(mark);
            if commit.parse(self.repo) != 0 {
                return;
            }
            self.rev_list.put(commit);
            if !commit.obj().has(COMMON) {
                self.non_common_revs += 1;
            }
        }
    }

    fn set_common(&mut self, commit: CommitRef) {
        commit.obj().set_flags(COMMON);
        if commit.obj().has(SEEN) && !commit.obj().has(POPPED) {
            self.non_common_revs -= 1;
        }
    }

    /// Marks a rev and its ancestors as common. In some cases, it is desirable to
    /// mark only the ancestors (for example when only the server does not yet know
    /// that they are common).
    fn mark_common(&mut self, commit: CommitRef, ancestors_only: bool, dont_parse: bool) {
        if commit.obj().has(COMMON) {
            return;
        }
        let mut stack = vec![commit];
        if !ancestors_only {
            self.set_common(commit);
        }
        while let Some(commit) = stack.pop() {
            if !commit.obj().has(SEEN) {
                self.rev_list_push(commit, SEEN);
                continue;
            }
            if !commit.obj().parsed() && !dont_parse && commit.parse(self.repo) != 0 {
                continue;
            }
            for parent in list_iter(commit.parents()) {
                if !parent.obj().has(COMMON) {
                    self.set_common(parent);
                    stack.push(parent);
                }
            }
        }
    }
}

impl FetchNegotiator for DefaultNegotiator {
    fn known_common(&mut self, c: CommitRef) {
        if !c.obj().has(SEEN) {
            self.rev_list_push(c, COMMON_REF | SEEN);
            self.mark_common(c, true, true);
        }
    }

    fn add_tip(&mut self, c: CommitRef) {
        self.rev_list_push(c, SEEN);
    }

    /// Get the next rev to send, ignoring the common.
    fn next(&mut self) -> Option<ObjectId> {
        loop {
            if self.non_common_revs == 0 {
                return None;
            }
            let commit = self.rev_list.get()?;
            commit.parse(self.repo);
            commit.obj().set_flags(POPPED);
            let common = commit.obj().has(COMMON);
            if !common {
                self.non_common_revs -= 1;
            }
            // If it is common, do not send "have", and ignore ancestors. If it is the
            // tip of a common ref, send "have", and ignore ancestors. Otherwise, send
            // "have", also for its ancestors.
            let mark = if common || commit.obj().has(COMMON_REF) { COMMON | SEEN } else { SEEN };
            for parent in list_iter(commit.parents()) {
                if !parent.obj().has(SEEN) {
                    self.rev_list_push(parent, mark);
                }
                if mark & COMMON != 0 {
                    self.mark_common(parent, true, false);
                }
            }
            if !common {
                return Some(commit.obj().oid);
            }
        }
    }

    fn ack(&mut self, c: CommitRef) -> bool {
        let known_to_be_common = c.obj().has(COMMON);
        self.mark_common(c, false, true);
        known_to_be_common
    }

    fn have_sent(&mut self, c: CommitRef) {
        if c.parse(self.repo) == 0 {
            self.mark_common(c, false, false);
        }
    }
}
