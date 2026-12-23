//! Supplies the information needed to negotiate the contents of the to-be-sent
//! packfile during a fetch. Ported from fetch-negotiator.c.

use crate::alloc::CommitRef;
use crate::hash::ObjectId;
use crate::negotiator::{default, noop, skipping};
use crate::repository::{FetchNegotiation, Repository};

/// `struct fetch_negotiator`
///
/// To set up the negotiator, call [`fetch_negotiator_init`], then
/// `known_common()` (0 or more times), then `add_tip()` (0 or more times).
///
/// Then, when "have" lines are required, call `next()`. Call `ack()` to report
/// what the server tells us.
pub trait FetchNegotiator {
    /// Before negotiation starts, indicate that the server is known to have this
    /// commit.
    fn known_common(&mut self, c: CommitRef);

    /// Once this function is invoked, `known_common()` cannot be invoked any more.
    ///
    /// Indicate that this commit and all its ancestors are to be checked for
    /// commonality with the server.
    fn add_tip(&mut self, c: CommitRef);

    /// Once this function is invoked, `known_common()` and `add_tip()` cannot be
    /// invoked any more.
    ///
    /// Return the next commit that the client should send as a "have" line.
    fn next(&mut self) -> Option<ObjectId>;

    /// Inform the negotiator that the server has the given commit. This method must
    /// only be called on commits returned by `next()`. Returns whether it was known
    /// to be common.
    fn ack(&mut self, c: CommitRef) -> bool;

    /// Inform the negotiator that this commit has already been sent as a "have"
    /// line outside of the negotiator's control. The negotiator should avoid
    /// outputting it from `next()` and may use it to optimize further negotiation
    /// (e.g., by treating it and its ancestors as common).
    fn have_sent(&mut self, c: CommitRef);
}

/// A negotiator based on the repository settings.
pub fn fetch_negotiator_init(r: &'static Repository) -> Box<dyn FetchNegotiator> {
    match r.settings().fetch_negotiation_algorithm {
        FetchNegotiation::Skipping => Box::new(skipping::SkippingNegotiator::new(r)),
        FetchNegotiation::Noop => fetch_negotiator_init_noop(),
        FetchNegotiation::Consecutive => Box::new(default::DefaultNegotiator::new(r)),
    }
}

pub fn fetch_negotiator_init_noop() -> Box<dyn FetchNegotiator> {
    Box::new(noop::NoopNegotiator)
}
