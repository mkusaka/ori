//! F77/F78/F80/F99/F100: field scans and projections through the extension boundary.
#![feature(proc_macro_hygiene)]
#[path = "../../crates/fori/index/src/stat.rs"]
mod stat;
#[path = "../../crates/fori/index/src/stat_words.rs"]
mod stat_words;
#[path = "../../crates/fori/index/src/flags.rs"]
mod flags;
#[path = "../../crates/fori/index/src/fixed.rs"]
mod fixed;
#[path = "../../crates/fori/index/src/varint.rs"]
mod varint;
#[path = "../../crates/fori/index/src/plain.rs"]
mod plain;
#[path = "../../crates/fori/index/src/layout/header.rs"]
mod header;
#[path = "../../crates/fori/index/src/layout/name.rs"]
mod name;
#[path = "../../crates/fori/index/src/layout/compressed.rs"]
mod compressed;
#[path = "../../crates/fori/index/src/layout/uncompressed.rs"]
mod uncompressed;
#[path = "../../crates/fori/index/src/layout/scan.rs"]
mod scan;
#[path = "../../crates/fori/index/src/layout/arena.rs"]
mod arena;
#[path = "../../crates/fori/index/src/layout/storage.rs"]
mod storage;
mod v4_fields;
mod plain_projection;
#[path = "../../crates/fori/index/src/envelope.rs"]
mod envelope;
#[path = "../../crates/fori/index/src/dispatch.rs"]
mod dispatch;
#[path = "../../crates/fori/index/src/extension.rs"]
mod extension;
#[path = "../../crates/fori/index/src/sections.rs"]
mod sections;
mod handoff;
#[path = "../../crates/fori/index/src/offsets/table.rs"]
mod table;
#[path = "../../crates/fori/index/src/metadata.rs"]
mod metadata;
mod retained_rows;
mod restart_lookup;
mod observed;
use stat::StatData;
use vstd::prelude::*;
verus! {
type Cursor<'a> = (u8, &'a [u8]);
// Ordinal, bytes remaining at row start, object ID, primary flags, name.
type Row<'a> = (u32, usize, &'a [u8], u16, &'a [u8]);

fn word(a: [u8; 4]) -> (n: u32)
    ensures n == stat_words::be(a@, 0),
{
    a[0] as u32 * 0x1000000 + a[1] as u32 * 0x10000 + a[2] as u32 * 256 + a[3] as u32
}

fn find(s: &[u8]) -> (n: Option<usize>)
    ensures compressed::first(s@, n),
{
    let mut i = 0usize;
    while i < s.len()
        invariant i <= s@.len(), forall|j: int| 0 <= j < i ==> #[trigger] s@[j] != 0,
        decreases s.len() - i,
    {
        if s[i] == 0 { return Some(i); }
        i += 1;
    }
    None
}

spec fn field(s: Seq<u8>, width: u8, row: Row, rest: Seq<u8>) -> bool {
    let at = 40 + width as int;
    let bits = fixed::word(s, at);
    let h = at + if bits & 0x4000 != 0 { 4int } else { 2int };
    let len = row.4@.len();
    let end = h + len + 8 - (h + len) % 8;
    &&& row.1 == s.len()
    &&& h + len < end <= s.len()
    &&& row.2@ == s.subrange(40, at)
    &&& row.3 == bits
    &&& bits & 0x4000 != 0 ==> fixed::word(s, at + 2) & 0x9fff == 0
    &&& row.4@ == s.subrange(h, h + len)
    &&& uncompressed::accepts(s.skip(h), (bits & 4095) as usize, h as usize, len as usize)
    &&& rest == s.skip(end)
}

spec fn rejected(s: Seq<u8>, width: u8, rest: Seq<u8>) -> bool {
    ||| exists|e: fixed::Failure| #[trigger] header::parsed(s, width as usize, Err(e), rest)
    ||| exists|h: header::Header| #[trigger] header::parsed(s, width as usize, Ok(h), rest) &&
        forall|n: usize| !(#[trigger] uncompressed::accepts(rest, (h.bits & 4095) as usize,
            (s.len() - rest.len()) as usize, n))
}

fn read<'a>(i: u32, _: Option<Row<'a>>, cursor: &mut Cursor<'a>) -> (ret: Result<Row<'a>, u32>)
    ensures final(cursor).0 == old(cursor).0,
        ret is Ok ==> ret->Ok_0.0 == i && field(old(cursor).1@, old(cursor).0, ret->Ok_0, final(cursor).1@),
        ret is Err ==> ret->Err_0 == i && rejected(old(cursor).1@, old(cursor).0, final(cursor).1@),
{
    let size = cursor.1.len();
    let width = cursor.0 as usize;
    let result = header::read(&mut cursor.1, width, word);
    let h = match result {
        Err(e) => {
            assert(header::parsed(old(cursor).1@, width, Err(e), cursor.1@));
            return Err(i);
        },
        Ok(h) => h,
    };
    let tail = cursor.1;
    let header = size - tail.len();
    let expected = flags::expected(h.bits);
    proof {
        let bits = h.bits;
        assert(bits & 4095u16 <= 4095u16) by (bit_vector);
    }
    let length = uncompressed::read(&mut cursor.1, expected, header,
        || -> (n: Option<usize>) ensures compressed::first(tail@, n), { find(tail) });
    let Some(len) = length else {
        assert(header::parsed(old(cursor).1@, width, Ok(h), tail@));
        return Err(i);
    };
    assert(uncompressed::accepts(tail@, expected, header, len));
    let path = name::path(tail, 0, len).unwrap();
    proof {
        assert(path@ =~= old(cursor).1@.subrange(header as int, header + len));
        assert(cursor.1@ =~= old(cursor).1@.skip(header + uncompressed::end(header, len)));
    }
    Ok((i, size, h.id, h.bits, path))
}

spec fn start(input: Seq<u8>, row: Row) -> int { input.len() - row.1 }

spec fn interval(input: Seq<u8>, width: u8, rows: Seq<Row>, j: int, end: int) -> bool {
    let row = rows[j];
    let at = start(input, row);
    &&& row.0 == j
    &&& 0 <= at < end <= input.len()
    &&& j == 0 ==> at == 0
    &&& field(input.skip(at), width, row, input.skip(end))
    &&& row.2@ == input.subrange(at + 40, at + 40 + width)
    &&& ({
        let name = at + width + if row.3 & 0x4000 != 0 { 44int } else { 42int };
        &&& name + row.4@.len() < end
        &&& input.subrange(name, name + row.4@.len()) == row.4@
        &&& (end - at) % 8 == 0
    })
}

spec fn boundary(input: Seq<u8>, rows: Seq<Row>, j: int, end: int) -> int {
    if j + 1 == rows.len() { end } else { start(input, rows[j + 1]) }
}

spec fn partition(input: Seq<u8>, width: u8, rows: Seq<Row>, rest: Seq<u8>) -> bool {
    let end = input.len() - rest.len();
    &&& 0 <= end <= input.len()
    &&& rest == input.skip(end)
    &&& rows.len() == 0 ==> end == 0
    &&& forall|j: int| 0 <= j < rows.len() ==> #[trigger] interval(input, width, rows, j,
        boundary(input, rows, j, end))
}

proof fn append(input: Seq<u8>, width: u8, rows: Seq<Row>, prior: Seq<u8>, rest: Seq<u8>)
    requires rows.len() > 0, partition(input, width, rows.drop_last(), prior),
        rows.last().0 == rows.len() - 1, field(prior, width, rows.last(), rest),
    ensures partition(input, width, rows, rest),
{
    let prev = rows.drop_last();
    let row = rows.last();
    let at = start(input, row);
    let end = input.len() - rest.len();
    assert(rest =~= input.skip(end));
    assert(row.2@ =~= input.subrange(at + 40, at + 40 + width));
    let name = at + width + if row.3 & 0x4000 != 0 { 44int } else { 42int };
    assert(input.subrange(name, name + row.4@.len()) =~= row.4@);
    assert(interval(input, width, rows, rows.len() - 1, end));
    assert forall|j: int| 0 <= j < rows.len() implies #[trigger] interval(input, width, rows, j,
        boundary(input, rows, j, end)) by {
        if j < prev.len() {
            assert(interval(input, width, prev, j, boundary(input, prev, j, at)));
            assert(prev[j] == rows[j]);
            if j + 1 < prev.len() { assert(prev[j + 1] == rows[j + 1]); }
        }
    }
}

proof fn prefix(rows: Seq<Row>, initial: Cursor, current: Cursor)
    requires scan::chain(read, rows, initial, current), rows.len() <= u32::MAX,
    ensures current.0 == initial.0, partition(initial.1@, initial.0, rows, current.1@),
    decreases rows.len(),
{
    reveal_with_fuel(scan::chain, 2);
    reveal(scan::permits);
    let input = initial.1@;
    if rows.len() == 0 {
        assert(input.skip(0) =~= input);
        return;
    }
    let prev = rows.drop_last();
    let prior = choose|s| scan::chain(read, prev, initial, s) &&
        #[trigger] scan::permits(read, prev, s, current, Ok(rows.last()));
    prefix(prev, initial, prior);
    append(input, initial.0, rows, prior.1@, current.1@);
}

// Recover an arbitrary recorded path from the original input, not the reader's tail.
fn lookup(input: &[u8], width: u8, rows: &[Row], rest: &[u8], j: usize)
    requires partition(input@, width, rows@, rest@), j < rows@.len(), input@.len() <= u32::MAX,
{
    proof {
        assert(interval(input@, width, rows@, j as int,
            boundary(input@, rows@, j as int, input@.len() - rest@.len())));
    }
    let row = rows[j];
    let at = input.len() - row.1;
    let header = width as usize + if flags::extended(row.3) { 44 } else { 42 };
    let offset = (at + header) as u32;
    let length = row.4.len() as u32;
    let path = name::path(input, offset as usize, length as usize).unwrap();
    assert(path@ == row.4@);
    assert(row.0 == j);
}

spec fn complete(input: &[u8], width: u8, count: usize, rest: &[u8]) -> bool {
    exists|rows: Seq<Row>| rows.len() == count && #[trigger] partition(input@, width, rows, rest@)
}

fn collect(input: &[u8], width: u8, count: usize) -> (ret: Option<(Vec<Row<'_>>, &[u8])>)
    requires input@.len() <= u32::MAX,
    ensures count == 0 ==> ret is Some && ret->Some_0.1 == input,
        ret is Some ==> ret->Some_0.0.len() == count && partition(input@, width, ret->Some_0.0@, ret->Some_0.1@),
{
    let Some(total) = scan::admit(input.len(), width as usize, count) else {
        assert(count * (42 + width) > input@.len());
        return None;
    };
    let mut rows = Vec::new();
    let mut cursor = (width, input);
    let result = scan::collect(total, &mut rows, &mut cursor, read);
    proof {
        if result is Ok {
            prefix(rows@, (width, input), cursor);
            assert(rows@.len() == count && partition(input@, width, rows@, cursor.1@));
        } else {
            let prior = choose|s| scan::chain(read, rows@, (width, input), s) &&
                #[trigger] scan::permits(read, rows@, s, cursor, Err(result->Err_0));
            prefix(rows@, (width, input), prior);
            reveal(scan::permits);
            assert(result->Err_0 == rows@.len() < count);
            assert(partition(input@, width, rows@, prior.1@));
            assert(rejected(prior.1@, width, cursor.1@));
        }
    }
    if result.is_err() { return None; }
    Some((rows, cursor.1))
}

fn check(input: &[u8], width: u8, count: usize, j: usize) -> (ret: Option<&[u8]>)
    requires input@.len() <= u32::MAX,
    ensures count == 0 ==> ret == Some(input),
        ret is Some ==> complete(input, width, count, ret->Some_0) &&
            ret->Some_0@.len() <= input@.len() && ret->Some_0@ == input@.skip(input@.len() - ret->Some_0@.len()),
{
    let (rows, rest) = collect(input, width, count)?;
    if j < rows.len() {
        lookup(input, width, &rows, rest, j);
    }
    assert(complete(input, width, count, rest));
    Some(rest)
}
}
