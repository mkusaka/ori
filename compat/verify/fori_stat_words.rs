//! F49: recover the stat data and mode used in racy-slot decisions.
#![feature(proc_macro_hygiene)]
#[path = "../../crates/fori/index/src/fixed.rs"]
mod fixed;
#[path = "../../crates/fori/index/src/flags.rs"]
mod flags;
#[path = "../../crates/fori/index/src/stat.rs"]
mod stat;
#[path = "../../crates/fori/index/src/stat_words.rs"]
mod stat_words;
use stat::{StatData, Timestamp};
use vstd::prelude::*;

verus! {
fn big_endian(a: [u8; 4]) -> (n: u32)
    ensures n == stat_words::be(a@, 0),
{
    (a[0] as u32) * 0x1000000 + (a[1] as u32) * 0x10000 + (a[2] as u32) * 256 + a[3] as u32
}

proof fn unique(a: Seq<u8>, b: Seq<u8>, i: int)
    requires 0 <= i, i + 4 <= a.len(), i + 4 <= b.len(),
        stat_words::be(a, i) == stat_words::be(b, i),
    ensures a.subrange(i, i+4) == b.subrange(i, i+4),
{
    assert(a[i] == b[i]);
    assert(a[i+1] == b[i+1]);
    assert(a[i+2] == b[i+2]);
    assert(a[i+3] == b[i+3]);
    assert(a.subrange(i, i+4) =~= b.subrange(i, i+4));
}

fn rewrite(row: &[u8]) {
    let Some((stat, mode)) = stat_words::read(row, big_endian) else {
        assert(row@.len() < 40);
        return;
    };
    let mut block = Vec::new();
    stat_words::write(&mut block, stat, mode);
    proof {
        assert forall|j: int| 0 <= j < 40 implies block@[j] == row@[j] by {
            let i = (j / 4) * 4;
            assert(i == 0 || i == 4 || i == 8 || i == 12 || i == 16 || i == 20 ||
                i == 24 || i == 28 || i == 32 || i == 36);
            unique(block@, row@, i);
            assert(block@.subrange(i, i+4)[j-i] == block@[j]);
            assert(row@.subrange(i, i+4)[j-i] == row@[j]);
        }
        assert(block@ =~= row@.take(40));
    }
}

fn round_trip(mut out: Vec<u8>, s: StatData, mode: u32, id: &[u8], bits: u16, extra: u16,
    time: Timestamp, nanos: bool) {
    let start = out.len();
    stat_words::write(&mut out, s, mode);
    fixed::write(&mut out, id, bits, extra);
    let row = &out[start..];
    let fields = fixed::split(row, id.len()).unwrap();
    assert(fields.id@ == id@);
    let (decoded, kind) = stat_words::read(fields.stat, big_endian).unwrap();
    assert(decoded == s && kind == mode);
    let scan = decoded.is_racy(kind, time, nanos);
    let original = s.is_racy(mode, time, nanos);
    assert(scan == original);
}
}
