//! Eligibility checks only. The caller supplies membership and fresh identity checks.
#[cfg(verus_only)]
use vstd::prelude::*;

#[cfg_attr(verus_only, verus_spec(ret =>
    ensures ret == (seconds <= expiry),
))]
#[inline]
pub(super) fn old(seconds: i64, expiry: u64) -> bool {
    seconds <= 0 || seconds as u64 <= expiry
}

#[cfg_attr(verus_only, verus_spec(ret =>
    requires seconds > expiry ==> live.requires(()),
    ensures
        seconds <= expiry ==> ret,
        seconds > expiry ==> live.ensures((), ret),
))]
#[inline]
pub(super) fn candidate<F: FnOnce() -> bool>(seconds: i64, expiry: u64, live: F) -> bool {
    old(seconds, expiry) || live()
}

#[cfg_attr(verus_only, verus_verify)]
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Verification {
    Unchecked,
    // Placement hints only. A joined copy must still prove all source bytes.
    Prepared,
    // A source CRC/header scan alone never authorizes removing a duplicate.
    RepackSource,
    // The installed pack and index matched a receipt from this producer.
    RepackOutput,
    Full,
}

impl Verification {
    #[cfg_attr(verus_only, verus_spec(ret =>
        requires self == Self::Full || self == Self::RepackOutput ==> unchanged.requires(()),
        ensures
            self != Self::Full && self != Self::RepackOutput ==> !ret,
            self == Self::Full || self == Self::RepackOutput ==> unchanged.ensures((), ret),
    ))]
    #[inline]
    pub(super) fn verified<F: FnOnce() -> bool>(self, unchanged: F) -> bool {
        matches!(self, Self::Full | Self::RepackOutput) && unchanged()
    }

    #[cfg_attr(verus_only, verus_spec(ret =>
        requires self == Self::Prepared ==> checked.requires(()),
        ensures
            self == Self::Prepared ==> checked.ensures((), ret),
            self != Self::Prepared ==> ret == (self == Self::Full || self == Self::RepackSource),
    ))]
    #[inline]
    pub(super) fn source<F: FnOnce() -> bool>(self, checked: F) -> bool {
        matches!(self, Self::Full | Self::RepackSource) || matches!(self, Self::Prepared) && checked()
    }
}

#[test]
fn fresh_duplicates_need_a_mark() {
    let unexpected = || panic!("unexpected live lookup");
    assert!(candidate(i64::MIN, 0, unexpected));
    assert!(candidate(10, 10, unexpected));
    assert!(candidate(i64::MAX, u64::MAX, unexpected));
    assert!(!candidate(11, 10, || false));
    assert!(candidate(11, 10, || true));
}

#[test]
fn source_checks_do_not_certify_a_replacement() {
    use Verification::*;
    let unexpected = || panic!("unexpected metadata or catalog lookup");
    for state in [Unchecked, Prepared, RepackSource] {
        assert!(!state.verified(unexpected));
    }
    for state in [Full, RepackOutput] {
        assert!(!state.verified(|| false));
        assert!(state.verified(|| true));
    }
    assert!(!Unchecked.source(unexpected));
    assert!(!RepackOutput.source(unexpected));
    assert!(Full.source(unexpected));
    assert!(RepackSource.source(unexpected));
    assert!(!Prepared.source(|| false));
    assert!(Prepared.source(|| true));
}
