//! Sends no "have" lines at all. Ported from negotiator/noop.c.

use crate::alloc::CommitRef;
use crate::fetch_negotiator::FetchNegotiator;
use crate::hash::ObjectId;

pub struct NoopNegotiator;

impl FetchNegotiator for NoopNegotiator {
    fn known_common(&mut self, _: CommitRef) {}

    fn add_tip(&mut self, _: CommitRef) {}

    fn next(&mut self) -> Option<ObjectId> {
        None
    }

    fn ack(&mut self, _: CommitRef) -> bool {
        // This negotiator does not emit any commits, so there is no commit to be
        // acknowledged. If there is any ack, there is a bug.
        BUG!("ack with noop negotiator, which does not emit any commits");
    }

    fn have_sent(&mut self, _: CommitRef) {}
}
