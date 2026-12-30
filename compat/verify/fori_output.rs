//! F53: splice byte ranges, relocated row starts and rollback.
#![feature(proc_macro_hygiene)]
#[path = "../../crates/fori/index/src/emit/output.rs"]
mod output;
#[path = "../../crates/fori/index/src/offsets/raw.rs"]
mod raw;
use vstd::prelude::*;

verus! {
fn offset(v: &u32) -> (n: u32)
    ensures n == *v,
{ *v }

// The last row ends at the extension boundary, never at the end of the image.
fn interval(rows: &[u32], end: usize, first: usize, cursor: usize, source: &[u8], mut out: Vec<u8>)
    requires first <= cursor <= rows.len(), end <= source.len(),
        forall|i: int| 0 <= i < rows.len() ==> #[trigger] rows@[i] < end,
        forall|i: int, j: int| 0 <= i < j < rows.len() ==> rows@[i] < rows@[j],
{
    let from = output::boundary(rows, end, first, offset).unwrap();
    let to = output::boundary(rows, end, cursor, offset).unwrap();
    assert(from <= to <= end);
    assert((from == to) == (first == cursor));
    assert forall|j: int| 0 <= j < rows.len() implies
        (first <= j < cursor <==> from <= #[trigger] rows@[j] < to) by { }
    let base = out.len();
    output::copy(&mut out, source, from, to).unwrap();
    assert(out@.skip(base as int) =~= source@.subrange(from as int, to as int));
}

// For every relocated row, the returned position names the same source byte.
fn relocated(mut out: Vec<u8>, start: usize, mut offsets: Vec<u32>, source: &[u8], rows: &[u32],
    from: usize, to: usize)
    requires start <= out.len(), from <= to <= source.len(),
        forall|i: int| 0 <= i < rows.len() ==> from <= #[trigger] rows@[i] < to,
{
    let base = output::position(start, out.len());
    let first = offsets.len();
    if raw::relocate(rows, offset, from, base, &mut offsets).is_none() {
        return;
    }
    output::copy(&mut out, source, from, to).unwrap();
    assert(offsets@.len() == first + rows.len());
    assert forall|i: int| 0 <= i < rows.len() implies {
        let at = start + #[trigger] offsets@[first + i];
        &&& start + base <= at < out.len()
        &&& out@[at] == source@[rows@[i] as int]
    } by {
        assert(raw::shifted(rows@[i], offset, from, base, offsets@[first + i]));
        assert(offsets@[first + i] + from == base + rows@[i]);
    }
}

fn adjacent(mut out: Vec<u8>, start: usize, source: &[u8], a: usize, b: usize, c: usize)
    requires start <= out.len(), a <= b <= c <= source.len(), out.len() - start + (b - a) <= u32::MAX,
{
    let ghost before = out@;
    let mut marks = Vec::new();
    output::mark(&mut marks, start, out.len()).unwrap();
    output::copy(&mut out, source, a, b).unwrap();
    output::mark(&mut marks, start, out.len()).unwrap();
    output::copy(&mut out, source, b, c).unwrap();
    assert(marks@[1] - marks@[0] == b - a);
    assert(out@ =~= before + source@.subrange(a as int, c as int));
}

fn rollback<E>(mut out: Vec<u8>, candidate: &[u8], result: Result<(), E>) {
    let ghost before = out@;
    let start = out.len();
    out.extend_from_slice(candidate);
    let returned = output::finish(&mut out, start, result);
    assert(returned == result);
    assert(result is Err ==> out@ == before);
    assert(result is Ok ==> out@ == before + candidate@);
}
}
