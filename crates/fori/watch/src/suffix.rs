//! The delivered journal interval starts at a path boundary, or is unknown.
#[cfg(verus_only)]
use vstd::prelude::*;

#[cfg_attr(verus_only, verus_spec(ret =>
    ensures
        ret is Some <==> floor <= since && since - floor <= bytes@.len()
            && (since == floor || bytes@[(since - floor - 1) as int] == 0),
        ret is Some ==> (ret->Some_0)@ == bytes@.skip((since - floor) as int),
))]
pub(crate) fn suffix(bytes: &[u8], floor: u64, since: u64) -> Option<&[u8]> {
    let offset = since.checked_sub(floor)?;
    if offset > bytes.len() as u64 {
        return None;
    }
    let (before, after) = bytes.split_at_checked(offset as usize)?;
    if !before.is_empty() && before[before.len() - 1] != 0 {
        return None;
    }
    Some(after)
}
