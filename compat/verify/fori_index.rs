//! F07: commit, old shared-index retirement and notification after an edit.
#![feature(proc_macro_hygiene)]
#[path = "../../crates/fori/commands/src/effects/index/publication.rs"]
mod publication;

use vstd::prelude::*;

verus! {
fn transition<E: Copy>(edited: Result<(), E>, committed: Result<(), E>, notified: Result<(), E>,
                       base: Option<u64>, optional: bool) -> (ret: Result<(), E>)
    ensures
        edited is Err ==> ret == edited,
        edited is Ok && notified is Err ==> ret == notified,
        edited is Ok && notified is Ok && !optional ==> ret == committed,
        edited is Ok && notified is Ok && optional ==> ret is Ok,
{
    publication::finish(edited, || -> (result: Result<(), E>)
        requires edited is Ok,
        ensures result == committed,
    { committed }, base, |id: u64|
        requires edited is Ok, committed is Ok, base == Some(id),
    { }, || -> (result: Result<(), E>)
        requires edited is Ok,
        ensures result == notified,
    { notified }, optional)
}
}
