//! F06: handoff from guarded table installation to tables.list commit.
#![feature(proc_macro_hygiene)]
#[path = "../../crates/fori/refs/src/table/write/publication.rs"]
mod publication;

use vstd::prelude::*;

verus! {
// Distinguish the two failure states even when the underlying errors coincide.
enum Failure<E> {
    BeforeCommit(E),
    InCommit(E),
}

fn transition<E: Copy>(installed: Result<(), E>, checked: Result<(), E>, committed: Result<(), E>)
    -> (ret: Result<(), Failure<E>>)
    ensures
        (ret == Ok(())) == (installed is Ok && checked is Ok && committed is Ok),
        installed is Err ==> ret == Err(Failure::BeforeCommit(installed->Err_0)),
        installed is Ok && checked is Err ==> ret == Err(Failure::BeforeCommit(checked->Err_0)),
        installed is Ok && checked is Ok && committed is Err ==> ret == Err(Failure::InCommit(committed->Err_0)),
{
    publication::finish(installed, || -> (result: Result<(), E>)
        ensures result == checked,
    { checked }, |error: E| -> (result: Failure<E>)
        ensures result == Failure::BeforeCommit(error),
    { Failure::BeforeCommit(error) }, || -> (result: Result<(), Failure<E>>)
        ensures result == match committed {
            Ok(()) => Ok(()),
            Err(e) => Err(Failure::InCommit(e)),
        },
    {
        match committed {
            Ok(()) => Ok(()),
            Err(e) => Err(Failure::InCommit(e)),
        }
    })
}
}
