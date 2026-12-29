//! Public transaction control flow. The backend implements the state changes;
//! guards rule out invalid operations before any hook or backend call.
#[cfg(verus_only)]
use vstd::prelude::*;

#[cfg(not(verus_only))]
pub(super) trait Effects {
    type Error;
    fn check_prepare(&self);
    fn prepare_before_commit(&self) -> bool;
    fn abort_backend(&self) -> bool;
    fn validate(&mut self) -> Result<(), Self::Error>;
    fn hook(&self, phase: &str) -> bool;
    fn committed(&self);
    fn refused(&self, phase: &str) -> Result<(), Self::Error>;
    fn stage(&mut self) -> Result<(), Self::Error>;
    fn finish(&mut self) -> Result<(), Self::Error>;
    fn cancel(&mut self) -> Result<(), Self::Error>;
}

#[cfg(verus_only)]
verus! {
pub enum State { Open, Prepared, Closed }

pub trait Effects {
    type Error;
    spec fn state(&self) -> State;
    fn check_prepare(&self) ensures self.state() == State::Open;
    fn prepare_before_commit(&self) -> (needed: bool)
        ensures self.state() == (if needed { State::Open } else { State::Prepared });
    fn abort_backend(&self) -> (needed: bool)
        ensures self.state() == (if needed { State::Prepared } else { State::Open });
    fn validate(&mut self) -> (r: Result<(), Self::Error>)
        requires old(self).state() == State::Open,
        ensures final(self).state() == State::Open;
    fn hook(&self, phase: &str) -> bool;
    fn committed(&self) requires self.state() == State::Closed;
    fn refused(&self, phase: &str) -> (r: Result<(), Self::Error>)
        requires self.state() != State::Prepared,
        ensures false;
    fn stage(&mut self) -> (r: Result<(), Self::Error>)
        requires old(self).state() == State::Open,
        ensures final(self).state() == (if r.is_ok() { State::Prepared } else { State::Closed });
    fn finish(&mut self) -> (r: Result<(), Self::Error>)
        requires old(self).state() == State::Prepared,
        ensures final(self).state() == State::Closed;
    fn cancel(&mut self) -> (r: Result<(), Self::Error>)
        requires old(self).state() == State::Prepared,
        ensures final(self).state() == State::Closed;
}
}

#[cfg_attr(verus_only, verus_spec(r =>
    ensures final(tx).state() == (if old(tx).state() == State::Open { State::Open } else { State::Closed }),
        old(tx).state() != State::Closed,
))]
pub(super) fn abort<T: Effects>(tx: &mut T) -> Result<(), T::Error> {
    let result = if tx.abort_backend() { tx.cancel() } else { Ok(()) };
    tx.hook("aborted");
    result
}

#[cfg_attr(verus_only, verus_spec(r =>
    ensures old(tx).state() == State::Open,
        r.is_ok() == (final(tx).state() == State::Prepared),
))]
pub(super) fn prepare<T: Effects>(tx: &mut T) -> Result<(), T::Error> {
    tx.check_prepare();
    tx.validate()?;
    if !tx.hook("preparing") {
        let _ = abort(tx);
        return tx.refused("preparing");
    }
    tx.stage()?;
    if !tx.hook("prepared") {
        let _ = abort(tx);
        return tx.refused("prepared");
    }
    Ok(())
}

#[cfg_attr(verus_only, verus_spec(r =>
    ensures old(tx).state() != State::Closed,
        final(tx).state() == State::Closed || (old(tx).state() == State::Open && r.is_err() && final(tx).state() == State::Open),
))]
pub(super) fn commit<T: Effects>(tx: &mut T) -> Result<(), T::Error> {
    if tx.prepare_before_commit() {
        prepare(tx)?;
    }
    tx.finish()?;
    tx.committed();
    Ok(())
}
