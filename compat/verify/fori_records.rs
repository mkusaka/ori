//! F50: IEOT record production across splice pieces.
#![feature(proc_macro_hygiene)]
#[path = "../../crates/fori/index/src/offsets/block.rs"]
mod block;
#[path = "../../crates/fori/index/src/offsets/records.rs"]
mod records;
#[path = "../../crates/fori/index/src/stat.rs"]
mod stat;
#[path = "../../crates/fori/index/src/stat_words.rs"]
mod stat_words;
#[path = "../../crates/fori/index/src/offsets/table.rs"]
mod table;
use vstd::prelude::*;

verus! {
// Every successful restart extends the table by one pair, even for a one-row piece.
fn append(mut data: Vec<u8>, width: usize, entries: usize, first: usize, offset: usize)
    requires width > 0, first < entries <= u32::MAX, first % width == 0,
        offset <= u32::MAX, data@.len() + 12 <= u32::MAX,
{
    let ghost before = data@;
    let (n, restart) = records::run(&mut data, width, entries, first, 1, offset).unwrap();
    assert(n == 1 && restart);
    let mut wire = Vec::new();
    records::write(&data, &mut wire).unwrap();
    proof {
        let at = 12 + before.len() as int;
        assert(wire@.subrange(12, at) =~= before);
        assert(table::be(wire@, 4) == before.len() + 12);
        assert(table::be(wire@, at) == offset);
        let end = first + table::be(wire@, at + 4);
        assert(end == if first + width < entries { first + width } else { entries as int });
        assert(first < end <= entries);
    }
}

// The first piece ends inside a block; the next may cross into a short final block.
fn split(entries: usize, offset: usize, next: usize, len: usize)
    requires 3 <= entries <= u32::MAX, offset < next <= u32::MAX, 0 < len < (entries - 1) / 2 + 1,
{
    let mut data = Vec::new();
    let width = block::width(entries, 2);
    let (n, restart) = records::run(&mut data, width, entries, 0, len, offset).unwrap();
    assert(n == len && restart);
    proof {
        vstd::arithmetic::div_mod::lemma_small_mod(len as nat, width as nat);
        vstd::arithmetic::div_mod::lemma_mod_self_0(width as int);
    }
    let (m, middle) = records::run(&mut data, width, entries, n, entries - n, usize::MAX).unwrap();
    assert(n + m == width && !middle);
    let (k, last) = records::run(&mut data, width, entries, n + m, entries - width, next).unwrap();
    assert(last && n + m + k == entries);
    let mut wire = Vec::new();
    records::write(&data, &mut wire).unwrap();
    let payload = &wire[8..];
    let check = |i: usize, off: usize| -> (r: bool)
        ensures r == ((i == 0 && off == offset) || (i == width && off == next)),
        { (i == 0 && off == offset) || (i == width && off == next) };
    let starts = table::read(payload, entries, check);
    proof {
        assert(table::be(payload@, 0) == 1);
        let pairs = payload@.skip(4);
        assert(table::be(pairs, 0) == offset);
        assert(table::be(pairs, 4) == width);
        assert(table::be(pairs.skip(8), 0) == next);
        assert(table::be(pairs.skip(8), 4) == entries - width);
        assert(check.ensures((0usize, offset), true));
        assert(check.ensures((width, next), true));
        reveal_with_fuel(table::parse, 3);
        assert(starts is Some);
        assert(starts->Some_0@ =~= seq![0usize, width]);
    }
}
}
