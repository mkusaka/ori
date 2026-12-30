//! F93: serialization of the merged split-index stream, before extension forwarding.
use super::{Flags, StatData, expand::{self, Plain}, row};
use vstd::prelude::*;
verus! {

struct Entry<'a> {
    stat: (StatData, u32),
    id: &'a [u8],
    flags: Flags,
    stage: u8,
    path: &'a [u8],
}

spec fn extended(rows: Seq<Entry>, n: int) -> bool {
    exists|i: int| 0 <= i < n && (#[trigger] rows[i].flags.intent_to_add || rows[i].flags.skip_worktree)
}

spec fn version(rows: Seq<Entry>, n: int, initial: u32) -> u32 {
    if initial == 2 && extended(rows, n) { 3u32 } else { initial }
}

spec fn previous<'a>(rows: Seq<Entry<'a>>, i: int, empty: &'a [u8]) -> &'a [u8] {
    if i == 0 { empty } else { rows[i-1].path }
}

#[verifier::opaque]
spec fn field(bytes: Seq<u8>, start: int, end: int, e: Entry, prev: &[u8], compressed: bool) -> bool {
    let width = row::width(e.id@, e.flags);
    let name = start + width;
    &&& 0 <= start < name <= end <= bytes.len()
    &&& row::header(bytes.subrange(start, name), e.stat, e.id@, e.flags, e.stage, e.path@.len() as usize)
    &&& row::name(bytes.subrange(name, end), width, e.path@, if compressed { Some((prev, false)) } else { None })
}

// Endpoints are proof witnesses; the writer has no offset table.
spec fn image(rows: Seq<Entry>, ends: Seq<int>, bytes: Seq<u8>, prefix: Seq<u8>, empty: &[u8], v: u32) -> bool {
    &&& 0 < ends.len() <= rows.len() + 1 && ends[0] == prefix.len() && ends.last() == bytes.len()
    &&& prefix.len() <= bytes.len() && bytes.take(prefix.len() as int) == prefix
    &&& forall|i: int| 0 <= i < ends.len()-1 ==> field(bytes, #[trigger] ends[i], ends[i+1],
        rows[i], previous(rows, i, empty), v == 4)
}

proof fn preserve(old: Seq<u8>, new: Seq<u8>, start: int, end: int, e: Entry, prev: &[u8], compressed: bool)
    requires old.len() <= new.len(), new.take(old.len() as int) == old, field(old, start, end, e, prev, compressed),
    ensures field(new, start, end, e, prev, compressed),
{
    reveal(field);
    let name = start + row::width(e.id@, e.flags);
    assert(new.subrange(start, name) =~= old.subrange(start, name));
    assert(new.subrange(name, end) =~= old.subrange(name, end));
}

proof fn grow(rows: Seq<Entry>, ends: Seq<int>, old: Seq<u8>, new: Seq<u8>, prefix: Seq<u8>, empty: &[u8], v: u32)
    requires image(rows, ends, old, prefix, empty, v), ends.len() <= rows.len(),
        old.len() <= new.len(), new.take(old.len() as int) == old,
        field(new, old.len() as int, new.len() as int, rows[ends.len()-1], previous(rows, ends.len()-1, empty), v == 4),
    ensures image(rows, ends.push(new.len() as int), new, prefix, empty, v),
{
    assert(prefix.len() <= old.len());
    assert(new.take(prefix.len() as int) =~= old.take(prefix.len() as int));
    let next = ends.push(new.len() as int);
    assert forall|i: int| 0 <= i < next.len()-1 implies field(new, #[trigger] next[i], next[i+1],
        rows[i], previous(rows, i, empty), v == 4) by {
        if i < ends.len()-1 {
            preserve(old, new, ends[i], ends[i+1], rows[i], previous(rows, i, empty), v == 4);
        }
    }
}

fn stream<'a>(rows: &[Entry<'a>], bytes: Vec<u8>, initial: u32, empty: &'a [u8]) -> (result: Result<Plain<'a>, usize>)
    requires empty@.len() == 0, 2 <= initial <= 4,
        forall|i: int| 0 <= i < rows.len() ==> #[trigger] rows@[i].stage <= 3,
    ensures result is Ok <==> rows.len() <= u32::MAX &&
        (forall|i: int| 0 <= i < rows.len() ==> #[trigger] rows@[i].path@.len() > 0),
        result is Ok ==> {
            let out = result->Ok_0;
            &&& out.count == rows.len() && out.version == version(rows@, rows.len() as int, initial)
            &&& out.previous == previous(rows@, rows.len() as int, empty)
            &&& exists|ends: Seq<int>| ends.len() == rows.len() + 1 &&
                #[trigger] image(rows@, ends, out.bytes@, bytes@, empty, initial)
        },
        result is Err ==> {
            let i = result->Err_0;
            &&& i < rows.len() && i <= u32::MAX && (i == u32::MAX || rows@[i as int].path@.len() == 0)
            &&& forall|k: int| 0 <= k < i ==> #[trigger] rows@[k].path@.len() > 0
        },
{
    let mut out = Plain { bytes, version: initial, previous: empty, count: 0 };
    let mut i = 0usize;
    let ghost mut ends = seq![bytes@.len() as int];
    assert(bytes@.take(bytes@.len() as int) =~= bytes@);
    while i < rows.len()
        invariant i <= rows.len(), i == out.count, 2 <= initial <= 4,
            out.previous == previous(rows@, i as int, empty), out.version == version(rows@, i as int, initial),
            ends.len() == i + 1, image(rows@, ends, out.bytes@, bytes@, empty, initial),
            forall|k: int| 0 <= k < rows.len() ==> #[trigger] rows@[k].stage <= 3,
            forall|k: int| 0 <= k < i ==> #[trigger] rows@[k].path@.len() > 0,
        decreases rows.len() - i,
    {
        let e = &rows[i];
        let ghost prior = out.bytes@;
        if expand::append(&mut out, e.stat, e.id, e.flags, e.stage, e.path).is_none() { return Err(i); }
        proof {
            let name = prior.len() + row::width(e.id@, e.flags);
            let end = out.bytes@.len() as int;
            assert(out.bytes@.subrange(name, end) =~= out.bytes@.skip(name));
            assert(field(out.bytes@, prior.len() as int, end, *e, previous(rows@, i as int, empty), initial == 4)) by {
                reveal(field);
            }
            grow(rows@, ends, prior, out.bytes@, bytes@, empty, initial);
            ends = ends.push(end);
            assert(extended(rows@, i+1) == (extended(rows@, i as int) || e.flags.intent_to_add || e.flags.skip_worktree));
        }
        i += 1;
    }
    Ok(out)
}
}
