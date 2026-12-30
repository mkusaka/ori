//! IEOT records count the entire output block, not just the current splice piece.
use super::block;
use crate::stat_words::bytes;
#[cfg(verus_only)]
use vstd::prelude::*;

#[cfg(verus_only)]
verus! {
    pub(super) open spec fn count(width: usize, entries: usize, first: usize) -> int {
        if width < entries - first { width as int } else { entries - first }
    }

    pub(super) open spec fn record(before: Seq<u8>, after: Seq<u8>, offset: usize, nr: int) -> bool {
        let i = before.len() as int;
        &&& after.len() == i + 8
        &&& after.take(i) == before
        &&& crate::stat_words::be(after, i) == offset
        &&& crate::stat_words::be(after, i+4) == nr
    }
}

#[cfg_attr(verus_only, verus_spec(ret =>
    ensures ({
        let restart = width > 0 && first % width == 0;
        let nr = count(width, entries, first);
        &&& ret is Some <==> !restart || (first <= entries && offset <= u32::MAX && nr <= u32::MAX)
        &&& ret is Some ==> ({
            let (n, starts) = ret->Some_0;
            &&& starts == restart
            &&& n == if width == 0 || len < width - first % width { len as int } else { width - first % width }
            &&& 0 < len ==> 0 < n <= len
            &&& restart ==> record(old(out)@, final(out)@, offset, nr)
        })
        &&& (!restart || ret is None) ==> final(out)@ == old(out)@
    }),
))]
#[inline]
pub(super) fn run(
    out: &mut Vec<u8>,
    width: usize,
    entries: usize,
    first: usize,
    len: usize,
    offset: usize,
) -> Option<(usize, bool)> {
    let (n, restart) = block::run(width, first, len);
    if restart {
        let nr = block::rows(width, entries, first)?;
        let offset = u32::try_from(offset).ok()?;
        let nr = u32::try_from(nr).ok()?;
        let mut pair = [0; 8];
        pair[..4].copy_from_slice(&bytes(offset));
        pair[4..].copy_from_slice(&bytes(nr));
        out.extend_from_slice(&pair);
        #[cfg(verus_only)]
        proof! { assert(out@.take(old(out)@.len() as int) =~= old(out)@); }
    }
    Some((n, restart))
}

#[cfg_attr(verus_only, verus_spec(ret =>
    ensures ret is Some <==> data@.len() + 4 <= u32::MAX,
        (data@.len() == 0 || ret is None) ==> final(out)@ == old(out)@,
        data@.len() > 0 && ret is Some ==> ({
            let i = old(out)@.len() as int;
            &&& final(out)@.len() == i + 12 + data@.len()
            &&& final(out)@.take(i) == old(out)@
            &&& final(out)@.subrange(i, i+4) == seq![b'I', b'E', b'O', b'T']
            &&& crate::stat_words::be(final(out)@, i+4) == data@.len() + 4
            &&& crate::stat_words::be(final(out)@, i+8) == 1
            &&& final(out)@.skip(i+12) == data@
        }),
))]
#[inline]
pub(super) fn write(data: &[u8], out: &mut Vec<u8>) -> Option<()> {
    if !data.is_empty() {
        let size = u32::try_from(data.len()).ok()?.checked_add(4)?;
        let [a, b, c, d] = bytes(size);
        out.extend_from_slice(&[b'I', b'E', b'O', b'T', a, b, c, d, 0, 0, 0, 1]);
        out.extend_from_slice(data);
        #[cfg(verus_only)]
        proof! {
            let i = old(out)@.len() as int;
            assert(out@.take(i) =~= old(out)@);
            assert(out@.subrange(i, i+4) =~= seq![b'I', b'E', b'O', b'T']);
            assert(out@.skip(i+12) =~= data@);
        }
    }
    Some(())
}
