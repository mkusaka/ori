//! F70/F73/F74: index row serialization, header decoding and name recovery.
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
mod varint_inverse;
#[path = "../../crates/fori/index/src/compress.rs"]
mod compress;
#[path = "../../crates/fori/index/src/plain.rs"]
mod plain;
#[path = "../../crates/fori/index/src/row.rs"]
mod row;
#[path = "../../crates/fori/index/src/layout/header.rs"]
mod header;
#[path = "../../crates/fori/index/src/layout/name.rs"]
mod name;
#[path = "../../crates/fori/index/src/layout/compressed.rs"]
mod compressed;
#[path = "../../crates/fori/index/src/layout/uncompressed.rs"]
mod uncompressed;
#[path = "../../crates/fori/index/src/split/merge.rs"]
mod merge;
#[path = "../../crates/fori/index/src/split/expand.rs"]
mod expand;
#[path = "../../crates/fori/index/src/dispatch.rs"]
mod dispatch;
#[path = "../../crates/fori/index/src/extension.rs"]
mod extension;
#[path = "../../crates/fori/index/src/sections.rs"]
mod sections;
#[path = "../../crates/fori/index/src/envelope.rs"]
mod envelope;
#[path = "../../crates/fori/index/src/split/forward.rs"]
mod forward;
mod expanded_rows;
mod expanded_envelope;
#[path = "../../crates/fori/index/src/emit/output.rs"]
mod output;
#[path = "../../crates/fori/index/src/offsets/block.rs"]
mod block;
#[path = "../../crates/fori/index/src/offsets/records.rs"]
mod records;
mod restart_rows;
#[path = "../../crates/fori/index/src/offsets/raw.rs"]
mod raw;
mod raw_rows;
#[path = "../../crates/fori/index/src/offsets/table.rs"]
mod table;
mod old_restarts;
mod raw_selection;
mod raw_range;
#[path = "../../crates/fori/index/src/splice/plan.rs"]
mod plan;
#[path = "../../crates/fori/index/src/splice/visit.rs"]
mod visit;
mod mixed_rows;
#[path = "../../crates/fori/index/src/splice/cuts.rs"]
mod cuts;
mod cut_order;
mod cut_rows;
mod splice_records;
mod splice_restarts;
mod appended_rows;
use flags::Flags;
use stat::StatData;
use vstd::prelude::*;
verus! {
fn recover<'a>(disk: &'a [u8], header: &[u8], suffix: &[u8], stat: (StatData, u32), id: &[u8],
    flags: flags::Flags, stage: u8, len: usize, valid: bool,
    decode: impl Fn([u8; 4]) -> u32) -> (r: (&'a [u8], usize))
    requires disk@.len() <= usize::MAX, disk@ == header@ + suffix@,
        row::header(header@, stat, id@, flags, stage, len), stage <= 3,
        forall|a: [u8; 4]| #[trigger] decode.requires((a,)),
        forall|a: [u8; 4], n: u32| #[trigger] decode.ensures((a,), n) ==> n == stat_words::be(a@, 0),
    ensures r.0@ == suffix@, r.1 == if len < 4095 { len } else { 4095usize },
{
    let mut tail = disk;
    let result = header::read(&mut tail, id.len(), decode);
    proof {
        let i = 40 + id@.len() as int;
        assert(disk@.take(40) =~= header@.take(40));
        assert(disk@.subrange(40, i) =~= id@);
        assert(fixed::word(disk@, i) == fixed::word(header@, i));
        if flags.skip_worktree || flags.intent_to_add {
            assert(fixed::word(disk@, i+2) == fixed::word(header@, i+2));
        }
    }
    assert(result is Ok);
    let header::Header { stat: metadata, mode, id: object, bits, extra } = result.ok().unwrap();
    assert(object@ == id@);
    assert(metadata == stat.0 && mode == stat.1);
    assert(tail@ =~= suffix@);
    let decoded = flags::decode(bits, extra, valid);
    assert(decoded.assume_valid == flags.assume_valid);
    assert(decoded.skip_worktree == flags.skip_worktree);
    assert(decoded.intent_to_add == flags.intent_to_add);
    assert(decoded.fsmonitor_valid == valid);
    assert((bits >> 12) & 3 == stage as u16);
    let expected = flags::expected(bits);
    assert(expected == if len < 4095 { len } else { 4095usize });
    (tail, expected)
}

fn plain_name<'a>(tail: &'a [u8], field: Ghost<Seq<u8>>, following: Ghost<Seq<u8>>, header: usize, expected: usize, path: &[u8],
    find: impl Fn(&[u8]) -> Option<usize>) -> (rest: &'a [u8])
    requires tail@ == field@ + following@, header + tail@.len() <= usize::MAX,
        row::name(field@, header as int, path@, None),
        expected == if path@.len() < 4095 { path@.len() } else { 4095nat },
        forall|s: &[u8]| #[trigger] find.requires((s,)),
        forall|s: &[u8], n: Option<usize>| #[trigger] find.ensures((s,), n) ==> compressed::first(s@, n),
    ensures (forall|i: int| 0 <= i < path@.len() ==> path@[i] != 0) ==> rest@ == following@,
{
    let mut cursor = tail;
    let result = uncompressed::read(&mut cursor, expected, header, || -> (n: Option<usize>)
        ensures compressed::first(tail@, n), { find(tail) });
    let len = path.len();
    proof {
        assert(tail@.take(len as int) =~= path@);
        assert forall|i: int| len <= i < field@.len() implies #[trigger] tail@[i] == 0 by {
            assert(tail@[i] == field@[i]);
        }
        if len < 4095 || (forall|i: int| 0 <= i < len ==> path@[i] != 0) {
            if len >= 4095 {
                assert forall|i: int| 0 <= i < len implies #[trigger] tail@[i] != 0 by {
                    assert(tail@[i] == path@[i]);
                }
                assert(compressed::first(tail@, Some(len)));
            }
            assert(uncompressed::accepts(tail@, expected, header, len));
            assert(result == Some(len));
            assert(cursor@ =~= following@);
        }
    }
    if let Some(n) = result {
        assert(uncompressed::accepts(tail@, expected, header, n));
        let borrowed = name::path(tail, 0, n).unwrap();
        assert(n == len ==> borrowed@ == path@);
    }
    cursor
}

// The reader gets only the header's remaining bytes and decoded length.
fn compressed_name<'a>(tail: &'a [u8], field: Ghost<Seq<u8>>, following: Ghost<Seq<u8>>, expected: usize, path: &[u8],
    previous: &[u8], restart: bool, arena: &[u8], limit: usize,
    find: impl Fn(&[u8]) -> Option<usize>) -> (remaining: &'a [u8])
    requires tail@ == field@ + following@,
        row::name(field@, 0, path@, Some((previous, restart))),
        expected == if path@.len() < 4095 { path@.len() } else { 4095nat },
        forall|s: &[u8]| #[trigger] find.requires((s,)),
        forall|s: &[u8], n: Option<usize>| #[trigger] find.ensures((s,), n) ==> compressed::first(s@, n),
    ensures previous.len() <= arena.len() <= limit &&
        (forall|i: int| 0 <= i < path@.len() ==> path@[i] != 0) ==> remaining@ == following@,
{
    let ghost n = choose|n: int| #[trigger] compress::shared(previous@, path@, restart, n) &&
        field@ == (varint::encoded(previous@.len() - n, 0) + path@.skip(n)).push(0);
    assert(previous@.take(n) + path@.skip(n) =~= path@);
    proof {
        if restart { assert(field@ =~= (varint::encoded(previous@.len() as int, 0) + path@).push(0)); }
    }
    let used = arena.len();
    if previous.len() > used || used > limit { return tail; }
    let mut cursor = tail;
    let result = compressed::read(&mut cursor, used, previous.len(), limit, expected, find);
    let _ = path.len();
    proof {
        let suffix = path@.skip(n);
        let rest = suffix.push(0) + following@;
        assert(tail@ =~= varint::encoded(previous@.len() - n, 0) + rest);
        varint_inverse::inverse(previous@.len() - n, 0, rest);
        if forall|i: int| 0 <= i < path@.len() ==> path@[i] != 0 {
            assert forall|i: int| 0 <= i < suffix.len() implies #[trigger] rest[i] != 0 by {
                assert(rest[i] == path@[n+i]);
            }
            assert(rest[suffix.len() as int] == 0);
            compressed::unique(rest, Some(suffix.len() as usize));
            assert(rest.skip(suffix.len() as int + 1) =~= following@);
            assert(cursor@ == following@);
            assert(result is Ok <==> used + path@.len() <= limit);
            assert(result == Err(name::Failure::Limit) <==> used + path@.len() > limit);
            if let Ok(parts) = &result {
                let start = parts.prefix.start as int;
                let end = parts.prefix.end as int;
                assert(start == used - previous@.len());
                assert(end == start + n);
                assert(parts.len == path@.len());
                assert(parts.suffix@ =~= suffix);
                if restart || arena@.skip(start) == previous@ {
                    assert(arena@.subrange(start, end) =~= previous@.take(n));
                    assert(arena@.subrange(start, end) + parts.suffix@ =~= path@);
                }
            }
        }
    }
    cursor
}

fn check(mut out: Vec<u8>, stat: (stat::StatData, u32), id: &[u8], flags: flags::Flags,
    stage: u8, path: &[u8], v4: Option<(&[u8], bool)>, valid: bool, following: &[u8], arena: &[u8], limit: usize,
    decode: impl Fn([u8; 4]) -> u32, find: impl Fn(&[u8]) -> Option<usize>)
    requires forall|s: &[u8]| #[trigger] find.requires((s,)),
        forall|s: &[u8], n: Option<usize>| #[trigger] find.ensures((s,), n) ==> compressed::first(s@, n),
        stage <= 3, forall|a: [u8; 4]| #[trigger] decode.requires((a,)),
        forall|a: [u8; 4], n: u32| #[trigger] decode.ensures((a,), n) ==> n == stat_words::be(a@, 0),
{
    let start = out.len();
    let ok = row::write(&mut out, stat, id, flags, stage, path, v4);
    assert(ok is Some);
    let end = out.len();
    let ghost written = out@;
    let width = 42 + id.len() + if flags.skip_worktree || flags.intent_to_add { 2 } else { 0 };
    out.extend_from_slice(following);
    let (_, disk) = out.split_at(start);
    let (header, suffix) = disk.split_at(width);
    assert(header@ =~= written.subrange(start as int, start + width));
    assert(disk@ =~= header@ + suffix@);
    let _ = disk.len();
    let (tail, expected) = recover(disk, header, suffix, stat, id, flags, stage, path.len(), valid, decode);
    let (name, rest) = suffix.split_at(end - start - width);
    assert(rest@ =~= following@);
    assert(name@ =~= written.skip(start + width));
    if let Some((previous, restart)) = v4 {
        assert(tail@ =~= name@ + following@);
        compressed_name(tail, Ghost(name@), Ghost(following@), expected, path, previous, restart, arena, limit, find);
    } else {
        assert((end - start) % 8 == 0);
        assert(1 <= name.len() - path.len() <= 8);
        assert(name@[path.len() as int] == 0);
        let consumed = disk.len() - tail.len();
        assert(tail@ =~= name@ + following@);
        plain_name(tail, Ghost(name@), Ghost(following@), consumed, expected, path, find);
    }
}
}
