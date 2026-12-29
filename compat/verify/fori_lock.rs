//! F05: lock cleanup with arbitrary metadata, parent observations and retry results.
#![feature(proc_macro_hygiene)]
#[path = "../../crates/fori/core/src/files/ownership.rs"]
mod ownership;

use vstd::prelude::*;

verus! {
fn cleanup(observed: (i128, u64), expected: (u64, u64), editable: bool, moved: bool) -> (ret: bool)
    ensures ret == ((observed.0 == expected.0 && observed.1 == expected.1) || (editable && !moved)),
{
    let original = ownership::same(observed.0, observed.1, expected);
    ownership::may_unlink(original, editable, || -> (changed: bool)
        ensures changed == moved,
    { moved })
}

fn read<T: Copy>(first: Result<T, i32>, io_error: i32, second: Result<T, i32>) -> (ret: Result<T, i32>)
    ensures ret == if first == Err(io_error) { second } else { first },
{
    ownership::inspect(first, |error: &i32| -> (transient: bool)
        ensures transient == (*error == io_error),
    { *error == io_error }, || -> (result: Result<T, i32>)
        ensures result == second,
    { second })
}

// Compose the two gates for the directory-relative unlink path. Even an editable
// name needs a successful observation; failed reads do not count as replacements.
fn checked_cleanup(first: Result<(i128, u64), i32>, io_error: i32,
                   second: Result<(i128, u64), i32>, expected: (u64, u64),
                   editable: bool, moved: bool) -> (ret: Result<bool, i32>)
    ensures ({
        let observation = if first == Err(io_error) { second } else { first };
        match observation {
            Err(e) => ret == Err(e),
            Ok((dev, ino)) => ret == Ok((dev == expected.0 && ino == expected.1) || (editable && !moved)),
        }
    }),
{
    let observed = read(first, io_error, second)?;
    Ok(cleanup(observed, expected, editable, moved))
}
}
