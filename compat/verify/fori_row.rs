//! F70: complete index row serialization at an arbitrary append offset.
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
#[path = "../../crates/fori/index/src/compress.rs"]
mod compress;
#[path = "../../crates/fori/index/src/plain.rs"]
mod plain;
#[path = "../../crates/fori/index/src/row.rs"]
mod row;
use vstd::prelude::*;
verus! {
fn recover(disk: &[u8], header: &[u8], suffix: &[u8], stat: (stat::StatData, u32), id: &[u8],
    flags: flags::Flags, stage: u8, len: usize, valid: bool,
    decode: impl Fn([u8; 4]) -> u32)
    requires disk@ == header@ + suffix@, row::header(header@, stat, id@, flags, stage, len), stage <= 3,
        forall|a: [u8; 4]| #[trigger] decode.requires((a,)),
        forall|a: [u8; 4], n: u32| #[trigger] decode.ensures((a,), n) ==> n == stat_words::be(a@, 0),
{
    let fields = fixed::split(disk, id.len()).unwrap();
    assert(fields.id@ =~= id@);
    assert(fields.stat@ =~= header@.take(40));
    let (metadata, mode) = stat_words::read(fields.stat, decode).unwrap();
    assert(metadata == stat.0 && mode == stat.1);
    let mut tail = fields.tail;
    proof {
        let i = 40 + id@.len() as int;
        assert(tail@[0] == header@[i] && tail@[1] == header@[i+1]);
        assert(fixed::word(tail@, 0) == fixed::word(header@, i));
        if flags.skip_worktree || flags.intent_to_add {
            assert(tail@[2] == header@[i+2] && tail@[3] == header@[i+3]);
            assert(fixed::word(tail@, 2) == fixed::word(header@, i+2));
        }
    }
    let result = fixed::read(&mut tail);
    assert(result is Ok);
    let (bits, extra) = result.ok().unwrap();
    assert(tail@ =~= suffix@);
    let decoded = flags::decode(bits, extra, valid);
    assert(decoded.assume_valid == flags.assume_valid);
    assert(decoded.skip_worktree == flags.skip_worktree);
    assert(decoded.intent_to_add == flags.intent_to_add);
    assert(decoded.fsmonitor_valid == valid);
    assert((bits >> 12) & 3 == stage as u16);
    let expected = flags::expected(bits);
    assert(expected == if len < 4095 { len } else { 4095usize });
}

fn check(mut out: Vec<u8>, stat: (stat::StatData, u32), id: &[u8], flags: flags::Flags,
    stage: u8, path: &[u8], v4: Option<(&[u8], bool)>, valid: bool, following: &[u8],
    decode: impl Fn([u8; 4]) -> u32)
    requires stage <= 3, forall|a: [u8; 4]| #[trigger] decode.requires((a,)),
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
    recover(disk, header, suffix, stat, id, flags, stage, path.len(), valid, decode);
    let (name, rest) = suffix.split_at(end - start - width);
    assert(rest@ =~= following@);
    assert(name@ =~= written.skip(start + width));
    if let Some((previous, restart)) = v4 {
        proof {
            let n = choose|n: int| #[trigger] compress::shared(previous@, path@, restart, n) &&
                name@ == (varint::encoded(previous@.len() - n, 0) + path@.skip(n)).push(0);
            assert(previous@.take(n) + path@.skip(n) =~= path@);
            if restart { assert(name@ =~= (varint::encoded(previous@.len() as int, 0) + path@).push(0)); }
        }
    } else {
        assert((end - start) % 8 == 0);
        assert(1 <= name.len() - path.len() <= 8);
        assert(name@[path.len() as int] == 0);
    }
}
}
