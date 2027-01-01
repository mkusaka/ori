//! A captured worktree is not authorization to change the live checkout.
#[cfg(verus_only)]
use vstd::prelude::*;

#[cfg_attr(verus_only, verus_spec(ret =>
    ensures ret == if stored is Err { stored } else if rooted is Err { rooted } else { observed },
))]
#[inline]
pub(crate) fn ready<E>(stored: Result<(), E>, rooted: Result<(), E>, observed: Result<(), E>) -> Result<(), E> {
    stored?;
    rooted?;
    observed
}
