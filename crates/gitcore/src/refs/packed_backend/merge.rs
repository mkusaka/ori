//! The merge of the records of a `packed-refs` file with the updates of a transaction. compat/verify/packed_refs.rs proves what the
//! attributes for Verus say, which other compilers do not see.

use std::cmp::Ordering;
#[cfg(verus_only)]
use {
    crate::{Records, merged, merging, state},
    vstd::prelude::*,
};

#[cfg(verus_only)]
verus! { broadcast use crate::merge_laws; }

/// The records of the present file from the current one on, the updates, and the file that is written.
#[cfg_attr(verus_only, verus_verify)]
pub trait Merge {
    type Error;

    /// The name of the current record; `None` behind the last one.
    #[cfg_attr(verus_only, verus_spec(ret =>
        ensures match ret {
            Some(name) => state(self).old.len() > 0 && name@ == state(self).old[0].0,
            None => state(self).old.len() == 0,
        },
    ))]
    fn old_name(&self) -> Option<&[u8]>;

    /// The name of update `i`; `None` behind the last one.
    #[cfg_attr(verus_only, verus_spec(ret =>
        ensures match ret {
            Some(name) => i < state(self).updates.len() <= usize::MAX && name@ == state(self).updates[i as int].name,
            None => i >= state(self).updates.len(),
        },
    ))]
    fn update_name(&self, i: usize) -> Option<&[u8]>;

    /// Whether update `i` has a new value, which can be that the reference is deleted.
    #[cfg_attr(verus_only, verus_spec(ret =>
        requires i < state(self).updates.len(),
        ensures ret == state(self).updates[i as int].changes,
    ))]
    fn has_new_value(&self, i: usize) -> bool;

    /// Checks the old value that update `i` expects, if any, against the current record, or against that there is none. Returns false if
    /// the update was rejected and is no longer there.
    #[cfg_attr(verus_only, verus_spec(ret =>
        requires i < state(old(self)).updates.len(),
        ensures match ret {
            Ok(true) => state(final(self)) == state(old(self)),
            Ok(false) => state(final(self)) == (Records { updates: state(old(self)).updates.remove(i as int), ..state(old(self)) }),
            Err(_) => true,
        },
    ))]
    fn check_old_value(&mut self, i: usize, exists: bool) -> Result<bool, Self::Error>;

    /// Goes to the next record.
    #[cfg_attr(verus_only, verus_spec(
        requires state(old(self)).old.len() > 0,
        ensures state(final(self)) == (Records { old: state(old(self)).old.drop_first(), ..state(old(self)) }),
    ))]
    fn skip_old(&mut self);

    /// Writes the current record as it is, and goes to the next one.
    #[cfg_attr(verus_only, verus_spec(ret =>
        requires state(old(self)).old.len() > 0,
        ensures ret is Ok ==> state(final(self)) == (Records {
            old: state(old(self)).old.drop_first(),
            written: state(old(self)).written.push(state(old(self)).old[0]),
            ..state(old(self))
        }),
    ))]
    fn keep_old(&mut self) -> Result<(), Self::Error>;

    /// Writes the new value of update `i`, unless the reference is deleted.
    #[cfg_attr(verus_only, verus_spec(ret =>
        requires i < state(old(self)).updates.len(),
        ensures ret is Ok ==> state(final(self)) == (Records {
            written: match state(old(self)).updates[i as int].value {
                Some(value) => state(old(self)).written.push((state(old(self)).updates[i as int].name, value)),
                None => state(old(self)).written,
            },
            ..state(old(self))
        }),
    ))]
    fn write_update(&mut self, i: usize) -> Result<(), Self::Error>;
}

/// Iterates in parallel through the current references and the updates, which
/// are sorted by name.
#[cfg_attr(verus_only, verus_spec(ret =>
    requires
        state(old(s)).sorted(),
        state(old(s)).written.len() == 0,
    ensures
        ret is Ok ==> merged(state(old(s)), state(final(s))),
))]
pub fn merge<S: Merge>(s: &mut S) -> Result<(), S::Error> {
    let mut i = 0;
    #[cfg_attr(verus_only, verus_spec(
        invariant
            merging(state(old(s)), state(s), i as int),
        decreases state(s).old.len() + state(s).updates.len() - i,
    ))]
    loop {
        let cmp = match (s.old_name(), s.update_name(i)) {
            (None, None) => return Ok(()),
            (Some(_), None) => Ordering::Less,
            (None, Some(_)) => Ordering::Greater,
            (Some(old), Some(new)) => old.cmp(new),
        };
        let both = matches!(cmp, Ordering::Equal);
        let no_update = matches!(cmp, Ordering::Less);
        // Rejected updates are removed from the list.
        if !no_update && !s.check_old_value(i, both)? {
            continue;
        }
        if !no_update && (!both || s.has_new_value(i)) {
            // The update takes precedence over the old value.
            if both {
                s.skip_old();
            }
            s.write_update(i)?;
            i += 1;
        } else {
            // The update doesn't actually want to change anything.
            if both {
                i += 1;
            }
            s.keep_old()?;
        }
    }
}
