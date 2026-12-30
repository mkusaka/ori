//! The ten big-endian words before an index entry's object ID.
use super::stat::{StatData, Timestamp};
#[cfg(verus_only)]
use vstd::prelude::*;

#[cfg(verus_only)]
verus! {
    pub(crate) open spec fn be(b: Seq<u8>, i: int) -> int {
        b[i] * 0x1000000 + b[i+1] * 0x10000 + b[i+2] * 256 + b[i+3]
    }

    pub(super) open spec fn fields(b: Seq<u8>, i: int, s: StatData, mode: u32) -> bool {
        &&& s.ctime.sec == be(b, i)
        &&& s.ctime.nsec == be(b, i+4)
        &&& s.mtime.sec == be(b, i+8)
        &&& s.mtime.nsec == be(b, i+12)
        &&& s.dev == be(b, i+16)
        &&& s.ino == be(b, i+20)
        &&& mode == be(b, i+24)
        &&& s.uid == be(b, i+28)
        &&& s.gid == be(b, i+32)
        &&& s.size == be(b, i+36)
    }
}

#[cfg_attr(verus_only, verus_spec(ret =>
    requires i + 4 <= b@.len(),
        forall|a: [u8; 4]| #[trigger] decode.requires((a,)),
        forall|a: [u8; 4], n: u32| #[trigger] decode.ensures((a,), n) ==> n == be(a@, 0),
    ensures ret == be(b@, i as int),
))]
#[inline]
fn word(b: &[u8], i: usize, decode: &impl Fn([u8; 4]) -> u32) -> u32 {
    decode([b[i], b[i + 1], b[i + 2], b[i + 3]])
}

#[cfg_attr(verus_only, verus_spec(ret =>
    requires forall|a: [u8; 4]| #[trigger] decode.requires((a,)),
        forall|a: [u8; 4], n: u32| #[trigger] decode.ensures((a,), n) ==> n == be(a@, 0),
    ensures ret is Some <==> b@.len() >= 40,
        ret is Some ==> fields(b@, 0, ret->Some_0.0, ret->Some_0.1),
))]
// Let non-racy scans discard all nine stat words and load only the mode.
#[inline(always)]
pub(super) fn read(b: &[u8], decode: impl Fn([u8; 4]) -> u32) -> Option<(StatData, u32)> {
    if b.len() < 40 {
        return None;
    }
    let stat = StatData {
        ctime: Timestamp { sec: word(b, 0, &decode), nsec: word(b, 4, &decode) },
        mtime: Timestamp { sec: word(b, 8, &decode), nsec: word(b, 12, &decode) },
        dev: word(b, 16, &decode),
        ino: word(b, 20, &decode),
        uid: word(b, 28, &decode),
        gid: word(b, 32, &decode),
        size: word(b, 36, &decode),
    };
    Some((stat, word(b, 24, &decode)))
}

#[cfg_attr(verus_only, verus_spec(ret =>
    ensures be(ret@, 0) == n,
))]
#[inline]
pub(crate) fn bytes(n: u32) -> [u8; 4] {
    [(n / 0x1000000) as u8, (n / 0x10000 % 256) as u8, (n / 256 % 256) as u8, (n % 256) as u8]
}

#[cfg_attr(verus_only, verus_spec(
    ensures final(out)@.len() == old(out)@.len() + 40,
        final(out)@.take(old(out)@.len() as int) == old(out)@,
        fields(final(out)@, old(out)@.len() as int, s, mode),
))]
#[inline]
pub(super) fn write(out: &mut Vec<u8>, s: StatData, mode: u32) {
    let words = [s.ctime.sec, s.ctime.nsec, s.mtime.sec, s.mtime.nsec, s.dev, s.ino, mode, s.uid, s.gid, s.size];
    let mut block = [0; 40];
    let mut i = 0;
    #[cfg_attr(verus_only, verus_spec(
        invariant i <= 10,
            forall|j: int| 0 <= j < i ==> be(block@, 4*j) == #[trigger] words@[j],
        decreases 10 - i,
    ))]
    while i < 10 {
        block[4 * i..4 * i + 4].copy_from_slice(&bytes(words[i]));
        i += 1;
    }
    out.extend_from_slice(&block);
}
