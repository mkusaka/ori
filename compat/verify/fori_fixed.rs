//! F47: index stat, object ID and flag boundaries.
#![feature(proc_macro_hygiene)]
#[path = "../../crates/fori/index/src/fixed.rs"]
mod fixed;
#[path = "../../crates/fori/index/src/flags.rs"]
mod flags;
use vstd::prelude::*;

verus! {
proof fn inverse(s: Seq<u8>, i: int, value: u16)
    requires 0 <= i, i + 1 < s.len(), s[i] == (value / 256) as u8, s[i+1] == (value % 256) as u8,
    ensures fixed::word(s, i) == value,
{
    assert(value / 256 * 256 + value % 256 == value);
}

fn incomplete(row: &[u8], width: usize)
    requires row@.len() < 42 + width,
{
    if let Some(fields) = fixed::split(row, width) {
        let mut tail = fields.tail;
        let read = fixed::read(&mut tail);
        assert(read == Err::<(u16, u16), _>(fixed::Failure::Truncated));
        assert(tail == fields.tail);
    }
}

fn extension(bytes: &[u8])
    requires bytes@.len() >= 2, fixed::word(bytes@, 0) & 0x4000 != 0,
{
    let mut tail = bytes;
    let read = fixed::read(&mut tail);
    if bytes.len() < 4 {
        assert(read == Err::<(u16, u16), _>(fixed::Failure::Truncated));
        assert(tail@ == bytes@.skip(2));
    } else {
        assert(tail@ == bytes@.skip(4));
        let ghost extra = fixed::word(bytes@, 2);
        assert((extra & 0x9fff == 0) == (extra == 0 || extra == 0x2000 ||
            extra == 0x4000 || extra == 0x6000)) by (bit_vector);
        assert(read is Ok <==> extra == 0 || extra == 0x2000 || extra == 0x4000 || extra == 0x6000);
    }
}

fn round_trip(out: &mut Vec<u8>, id: &[u8], flags: flags::Flags, stage: u8, path: &[u8])
    requires old(out)@.len() >= 40, stage <= 3,
{
    let start = out.len() - 40;
    let (bits, extra) = flags.encode(stage, path.len());
    fixed::write(out, id, bits, extra);
    out.extend_from_slice(path);
    let (_, row) = out.as_slice().split_at(start);
    let parts = fixed::split(row, id.len());
    assert(parts is Some);
    let fields = parts.unwrap();
    assert(out@.take(start as int) =~= old(out)@.take(start as int));
    assert(fields.stat@ =~= old(out)@.skip(start as int));
    assert(fields.id@ =~= id@);
    let mut tail = fields.tail;
    proof {
        inverse(tail@, 0, bits);
        if extra != 0 { inverse(tail@, 2, extra); }
    }
    let read = fixed::read(&mut tail);
    assert(read == Ok::<(u16, u16), fixed::Failure>((bits, extra)));
    assert(tail@ =~= path@);
}
}
