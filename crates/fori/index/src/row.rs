//! Assemble one disk entry at an arbitrary position in an output buffer.
#[cfg(verus_only)]
use super::varint;
use super::{compress, fixed, flags::Flags, plain, stat::StatData, stat_words};
#[cfg(verus_only)]
use vstd::prelude::*;

#[cfg(verus_only)]
verus! {
    pub(super) open spec fn width(id: Seq<u8>, flags: Flags) -> int {
        42 + id.len() + if flags.skip_worktree || flags.intent_to_add { 2int } else { 0int }
    }

    pub(super) open spec fn header(s: Seq<u8>, stat: (StatData, u32), id: Seq<u8>, flags: Flags,
        stage: u8, len: usize) -> bool {
        let offset = 40 + id.len() as int;
        let bits = fixed::word(s, offset);
        let extended = flags.skip_worktree || flags.intent_to_add;
        let extra = if extended { fixed::word(s, offset + 2) } else { 0u16 };
        &&& s.len() == width(id, flags)
        &&& stat_words::fields(s.take(40), 0, stat.0, stat.1)
        &&& s.subrange(40, offset) == id
        &&& (bits & 0x8000 != 0) == flags.assume_valid
        &&& (bits & 0x4000 != 0) == extended
        &&& (bits >> 12) & 3 == stage as u16
        &&& bits & 4095 == if len < 4095 { len as u16 } else { 4095u16 }
        &&& (extra & 0x4000 != 0) == flags.skip_worktree
        &&& (extra & 0x2000 != 0) == flags.intent_to_add
        &&& extra & 0x9fff == 0
    }

    pub(super) open spec fn name(s: Seq<u8>, fixed: int, path: Seq<u8>, v4: Option<(&[u8], bool)>) -> bool {
        match v4 {
            None => {
                &&& s.len() == path.len() + 8 - (fixed + path.len()) % 8
                &&& s.take(path.len() as int) == path
                &&& forall|i: int| path.len() <= i < s.len() ==> #[trigger] s[i] == 0
            }
            Some((previous, restart)) => exists|n: int| #[trigger] compress::shared(previous@, path, restart, n) &&
                s == (varint::encoded(previous@.len() - n, 0) + path.skip(n)).push(0),
        }
    }

    proof fn project(s: Seq<u8>, i: int, stat: (StatData, u32))
        requires 0 <= i, i + 40 <= s.len(), stat_words::fields(s, i, stat.0, stat.1),
        ensures stat_words::fields(s.skip(i).take(40), 0, stat.0, stat.1),
    {
        assert forall|k: int| 0 <= k <= 36 implies #[trigger] stat_words::be(s.skip(i).take(40), k) ==
            stat_words::be(s, i + k) by {
            let b = s.skip(i).take(40);
            assert(b[k] == s[i+k]);
            assert(b[k+1] == s[i+k+1]);
            assert(b[k+2] == s[i+k+2]);
            assert(b[k+3] == s[i+k+3]);
        }
    }
}

#[cfg_attr(verus_only, verus_spec(
    requires stage <= 3,
    ensures final(out)@.len() == old(out)@.len() + width(id@, flags),
        final(out)@.take(old(out)@.len() as int) == old(out)@,
        header(final(out)@.skip(old(out)@.len() as int), stat, id@, flags, stage, len),
))]
#[inline(always)]
fn prefix(out: &mut Vec<u8>, stat: (StatData, u32), id: &[u8], flags: Flags, stage: u8, len: usize) {
    stat_words::write(out, stat.0, stat.1);
    #[cfg(verus_only)]
    proof! { project(out@, old(out)@.len() as int, stat); }
    let (bits, extra) = flags.encode(stage, len);
    fixed::write(out, id, bits, extra);
    #[cfg(verus_only)]
    proof! {
        let start = old(out)@.len() as int;
        let h = out@.skip(start);
        let i = 40 + id@.len() as int;
        assert(out@.take(start) =~= old(out)@);
        assert(h.take(40) =~= out@.take(start+40).skip(start).take(40));
        assert(h.subrange(40, i) =~= id@);
        assert(h[i] == (bits / 256) as u8 && h[i+1] == (bits % 256) as u8);
        assert(fixed::word(h, i) == bits);
        if extra != 0 {
            assert(h[i+2] == (extra / 256) as u8 && h[i+3] == (extra % 256) as u8);
            assert(fixed::word(h, i+2) == extra);
        }
        assert(header(h, stat, id@, flags, stage, len));
    }
}

#[cfg_attr(verus_only, verus_spec(ret =>
    requires stage <= 3,
    ensures ret is Some, ({
        let start = old(out)@.len() as int;
        let end = start + width(id@, flags);
        &&& final(out)@.len() >= end
        &&& final(out)@.take(start) == old(out)@
        &&& header(final(out)@.subrange(start, end), stat, id@, flags, stage, path@.len() as usize)
        &&& name(final(out)@.skip(end), width(id@, flags), path@, v4)
    }),
))]
#[inline(always)]
pub(super) fn write(
    out: &mut Vec<u8>,
    stat: (StatData, u32),
    id: &[u8],
    flags: Flags,
    stage: u8,
    path: &[u8],
    v4: Option<(&[u8], bool)>,
) -> Option<()> {
    let start = out.len();
    prefix(out, stat, id, flags, stage, path.len());
    #[cfg(verus_only)]
    let end = out.len();
    suffix(out, start, path, v4)?;
    #[cfg(verus_only)]
    proof! {
        assert(out@.take(start as int) =~= old(out)@);
        assert(out@.subrange(start as int, end as int) =~= out@.take(end as int).skip(start as int));
    }
    Some(())
}

#[cfg_attr(verus_only, verus_spec(ret =>
    requires start <= old(out)@.len(),
    ensures ret is Some, final(out)@.len() >= old(out)@.len(),
        final(out)@.take(old(out)@.len() as int) == old(out)@,
        name(final(out)@.skip(old(out)@.len() as int), old(out)@.len() - start, path@, v4),
))]
#[inline(always)]
fn suffix(out: &mut Vec<u8>, start: usize, path: &[u8], v4: Option<(&[u8], bool)>) -> Option<()> {
    #[cfg(verus_only)]
    let end = out.len();
    if let Some((previous, restart)) = v4 {
        compress::write(out, previous, path, restart)?;
        #[cfg(verus_only)]
        proof! {
            let n = choose|n: int| #[trigger] compress::shared(previous@, path@, restart, n) &&
                out@ == (old(out)@ + varint::encoded(previous@.len() - n, 0) + path@.skip(n)).push(0);
            assert(out@.skip(end as int) =~= (varint::encoded(previous@.len() - n, 0) + path@.skip(n)).push(0));
            assert(out@.take(end as int) =~= old(out)@);
        }
    } else {
        plain::write(out, start, path);
        #[cfg(verus_only)]
        proof! {
            assert(out@.take(end as int) =~= old(out)@);
            let s = out@.skip(end as int);
            assert(s.take(path@.len() as int) =~= out@.take(end + path@.len()).skip(end as int));
            assert(s.take(path@.len() as int) =~= path@);
            assert forall|i: int| path@.len() <= i < s.len() implies #[trigger] s[i] == 0 by {
                assert(s[i] == out@[end + i]);
            }
        }
    }
    Some(())
}
