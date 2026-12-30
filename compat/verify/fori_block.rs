//! F43: output block geometry and first-row prefix dependencies.
#![feature(proc_macro_hygiene)]
#[path = "../../crates/fori/index/src/offsets/block.rs"]
mod block;
#[path = "../../crates/fori/index/src/compress.rs"]
mod compress;
#[path = "../../crates/fori/index/src/varint.rs"]
mod varint;
use vstd::prelude::*;
use vstd::arithmetic::div_mod::*;

verus! {
// Only the first copied row can have a different predecessor. An original
// row zero has an empty predecessor, so its restart bit is immaterial.
fn reuse(first: usize, old: &[u8], previous: &[u8], path: &[u8], same: bool,
         was_restart: bool, restart: bool, kept: usize)
    requires same == (old@ == previous@), first == 0 ==> old@.len() == 0,
        compress::shared(old@, path@, was_restart, kept as int),
{
    let rewrite = block::rewrite(same, first, restart, was_restart);
    if !rewrite {
        assert(compress::shared(previous@, path@, restart, kept as int));
        assert(old@.len() - kept == previous@.len() - kept);
        assert(previous@.take(kept as int) + path@.skip(kept as int) =~= path@);
    }
    if !same || (first != 0 && was_restart != restart) {
        assert(rewrite);
    }
}

fn geometry(entries: usize, requested: usize) {
    let width = block::width(entries, requested);
    if width != 0 {
        let count = requested.min(entries);
        proof {
            let last = entries - 1;
            let c = count as int;
            lemma_fundamental_div_mod(last, c);
            assert(width - 1 == last / c);
            assert(c * (width - 1) <= last);
            assert(c * width >= entries) by (nonlinear_arith)
                requires c * (width - 1) + last % c == last, last % c < c, last == entries - 1;
        }
    }
}

proof fn inside(first: int, width: int, delta: int)
    requires first >= 0, width > 0, 0 < delta <= width - first % width,
    ensures (first + delta) % width == 0 <==> delta == width - first % width,
{
    let r = first % width + delta;
    lemma_add_mod_noop_right(delta, first, width);
    if r == width {
        lemma_mod_self_0(width);
    } else {
        lemma_small_mod(r as nat, width as nat);
    }
}

fn piece(width: usize, entries: usize, first: usize, available: usize)
    requires available > 0, first + available <= entries,
{
    let (len, restart) = block::run(width, first, available);
    let end = first + len;
    assert(first < end <= entries);
    if width == 0 {
        assert(!restart && len == available);
        return;
    }
    assert forall|i: int| first < i < end implies #[trigger] (i % (width as int)) != 0 by {
        inside(first as int, width as int, i - first);
    }
    if len < available {
        proof { inside(first as int, width as int, len as int); }
        assert(end % width == 0);
    }
    if restart {
        let record = block::rows(width, entries, first);
        assert(record is Some);
        let nr = record.unwrap();
        assert(len <= nr && nr <= width);
        assert(first + nr <= entries);
        assert(nr == width || first + nr == entries);
    }
}
}
