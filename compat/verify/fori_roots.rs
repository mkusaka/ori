//! F225: retain each supplied source, with operation roots kept separate for placement.
#![feature(proc_macro_hygiene)]
#[path = "../../crates/fori/commands/src/prune/root_set.rs"]
mod root_set;

use root_set::{Roots, Source};
use vstd::prelude::*;

verus! {
spec fn retained<T>(batch: Seq<(Source, T)>, operations: bool) -> Seq<T>
    decreases batch.len(),
{
    if batch.len() == 0 { Seq::empty() }
    else {
        let prior = retained(batch.drop_last(), operations);
        let (source, id) = batch.last();
        if (source is Operation) == operations { prior.push(id) } else { prior }
    }
}

// An arbitrary finite stream, including empty batches and repeated IDs.
fn scan<T: Copy>(batch: &[(Source, T)], status: Result<(), u8>) -> (ret: Result<Vec<T>, u8>)
    ensures status is Err ==> ret == Err(status->Err_0),
        status is Ok ==> ret is Ok && ret->Ok_0@ == retained(batch@, false) + retained(batch@, true),
{
    let mut roots = Roots { ordinary: Vec::new(), operations: Vec::new() };
    let mut i = 0;
    while i < batch.len()
        invariant i <= batch.len(),
            roots.ordinary@ == retained(batch@.take(i as int), false),
            roots.operations@ == retained(batch@.take(i as int), true),
        decreases batch.len() - i,
    {
        let (source, id) = batch[i];
        roots.record(source, id);
        proof {
            assert(batch@.take(i as int + 1).drop_last() =~= batch@.take(i as int));
            assert(batch@.take(i as int + 1).last() == (source, id));
        }
        i += 1;
    }
    assert(batch@.take(i as int) =~= batch@);
    Ok(roots.finish(status)?.into_all())
}

fn all_sources<T: Copy>(
    reference: T, head: T, old: T, new: T, entry: T, cache: T, operation: T, recent: T, kept: T,
    scan: Result<(), u8>,
) -> (ret: Result<Vec<T>, u8>)
    ensures
        scan is Err ==> ret == Err(scan->Err_0),
        scan is Ok ==> ret is Ok && ret->Ok_0@ == seq![reference, head, old, new, entry, cache, recent, kept, operation],
{
    let mut roots = Roots { ordinary: Vec::new(), operations: Vec::new() };
    roots.record(Source::Reference, reference);
    roots.record(Source::Head, head);
    roots.record(Source::LogOld, old);
    roots.record(Source::LogNew, new);
    roots.record(Source::Index, entry);
    roots.record(Source::CacheTree, cache);
    roots.record(Source::Operation, operation);
    roots.record(Source::Recent, recent);
    roots.record(Source::Kept, kept);
    Ok(roots.finish(scan)?.into_all())
}
}
