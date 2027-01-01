//! Eligibility from observations; callers still own reservation and revalidation.

#[cfg(verus_only)]
use vstd::prelude::*;

#[cfg_attr(verus_only, verus_verify)]
pub(super) const MAX_TEMPORARY_BYTES: u64 = 16 * 1024 * 1024;

#[cfg_attr(verus_only, verus_verify)]
pub(super) enum TemporaryKind {
    Staging { owned: bool },
    Other { regular: bool, links: u64, size: u64, reserved: bool },
}

#[cfg_attr(verus_only, verus_spec(ret =>
    ensures ret == (expiry > 0 && old && match kind {
        TemporaryKind::Staging { owned } => !owned,
        TemporaryKind::Other { regular, links, size, reserved } =>
            links == 1 && size <= MAX_TEMPORARY_BYTES && regular && !reserved,
    }),
))]
#[inline]
pub(super) fn temporary(expiry: u64, old: bool, kind: TemporaryKind) -> bool {
    expiry != 0
        && old
        && match kind {
            TemporaryKind::Staging { owned } => !owned,
            TemporaryKind::Other { regular, links, size, reserved } => {
                regular && !reserved && links == 1 && size <= MAX_TEMPORARY_BYTES
            }
        }
}

// None exempts a forced, remote, symbolic or broken ref from the merge check.
#[cfg_attr(verus_only, verus_spec(ret =>
    ensures ret ==> unchanged && !occupied && merged != Some(false),
        unchanged && !occupied && merged != Some(false) ==> ret,
))]
#[inline]
pub(super) fn branch(occupied: bool, unchanged: bool, merged: Option<bool>) -> bool {
    unchanged && !occupied && !matches!(merged, Some(false))
}

// None is a missing index. A nonregular index is not evidence of expiry.
#[cfg_attr(verus_only, verus_spec(ret =>
    ensures ret == (missing_checkout && (old_index == None || old_index == Some(true))),
))]
#[inline]
pub(super) fn registration(missing_checkout: bool, old_index: Option<bool>) -> bool {
    missing_checkout && !matches!(old_index, Some(false))
}
