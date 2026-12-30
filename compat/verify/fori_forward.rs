//! F38/F95: split index extension forwarding and reparse.
#![feature(proc_macro_hygiene)]
#[path = "../../crates/fori/index/src/dispatch.rs"]
mod dispatch;
#[path = "../../crates/fori/index/src/extension.rs"]
mod extension;
#[path = "../../crates/fori/index/src/split/forward.rs"]
mod forward;
#[path = "../../crates/fori/index/src/metadata.rs"]
mod metadata;
mod reparsed;
#[path = "../../crates/fori/index/src/sections.rs"]
mod sections;
use dispatch::{Extension, same};
use forward::{copy, kept, stale};
use vstd::prelude::*;

verus! {
// A plain source cannot contain link. Both paths therefore copy exactly
// the same bytes when the writer's admission check succeeds.
proof fn plain(rows: Seq<Extension>, bytes: Seq<u8>, n: int)
    requires 0 <= n <= rows.len(),
        forall|i: int| 0 <= i < rows.len() ==> !same(#[trigger] rows[i].tag, [b'l', b'i', b'n', b'k']),
    ensures kept(rows, bytes, n, true) == kept(rows, bytes, n, false),
    decreases n,
{
    if n > 0 {
        plain(rows, bytes, n - 1);
        assert(!same(rows[n - 1].tag, [b'l', b'i', b'n', b'k']));
    }
}

fn writer(rows: &[Extension], bytes: &[u8], mut delta: Vec<u8>)
    requires forall|i: int| 0 <= i < rows@.len() ==>
        8 <= (#[trigger] rows@[i]).payload.start <= rows@[i].payload.end <= bytes@.len(),
{
    if dispatch::first(rows, &[b'l', b'i', b'n', b'k']).is_some() { return; }
    let ghost prior = delta@;
    let result = copy::<false>(rows, bytes, &mut delta);
    assert(result is Some);
    proof {
        plain(rows@, bytes@, rows@.len() as int);
        assert(delta@ == prior + kept(rows@, bytes@, rows@.len() as int, true));
    }
}

proof fn size(rows: Seq<Extension>, bytes: Seq<u8>, base: int, end: int, n: int, expand: bool)
    requires 0 <= base <= end <= bytes.len(), 0 < n <= rows.len(),
        sections::bounded(rows, base, end),
    ensures kept(rows, bytes, n, expand).len() <= rows[n - 1].payload.end - base,
    decreases n,
{
    let row = rows[n - 1];
    assert(base + 8 <= row.payload.start <= row.payload.end <= bytes.len());
    if n > 1 {
        size(rows, bytes, base, end, n - 1, expand);
        assert(rows[n - 2].payload.end + 8 <= row.payload.start);
    } else {
        assert(kept(rows, bytes, 0, expand).len() == 0);
    }
}

fn parsed<const EXPAND: bool>(bytes: &[u8], start: usize, end: usize, mut out: Vec<u8>)
    requires start <= end <= bytes@.len(),
{
    let Ok(rows) = sections::read(&bytes[start..end], end) else { return };
    let ghost prior = out@;
    let result = copy::<EXPAND>(&rows, bytes, &mut out);
    assert(result is Some);
    proof {
        if rows@.len() > 0 {
            size(rows@, bytes@, start as int, end as int, rows@.len() as int, EXPAND);
            assert(rows@.last().payload.end <= end);
        }
        assert(out@.take(prior.len() as int) =~= prior);
        assert(out@.len() <= prior.len() + end - start);
    }
}

fn duplicate(rows: &[Extension], bytes: &[u8], mut out: Vec<u8>)
    requires rows@.len() == 3,
        forall|i: int| 0 <= i < 3 ==> 8 <= (#[trigger] rows@[i]).payload.start <= rows@[i].payload.end <= bytes@.len(),
        !stale(rows@[0].tag, true), stale(rows@[1].tag, true), rows@[2].tag == rows@[0].tag,
{
    let ghost prior = out@;
    let result = copy::<true>(rows, bytes, &mut out);
    assert(result is Some);
    proof {
        reveal_with_fuel(kept, 4);
        let a = rows@[0].payload;
        let b = rows@[2].payload;
        assert(out@ =~= prior + bytes@.subrange(a.start - 8, a.end as int)
            + bytes@.subrange(b.start - 8, b.end as int));
    }
}
}
