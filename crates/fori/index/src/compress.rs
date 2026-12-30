//! Index v4 names: a strip count followed by a terminated suffix.
use super::varint;
#[cfg(verus_only)]
use vstd::prelude::*;

#[cfg(verus_only)]
verus! {
pub(super) open spec fn shared(old: Seq<u8>, path: Seq<u8>, restart: bool, n: int) -> bool {
    &&& 0 <= n <= old.len()
    &&& n <= path.len()
    &&& old.take(n) == path.take(n)
    &&& if restart { n == 0 } else {
        n == old.len() || n == path.len() || old[n] != path[n]
    }
}
}

#[cfg_attr(verus_only, verus_spec(ret =>
    ensures shared(previous@, path@, restart, ret as int),
))]
#[inline]
fn common(previous: &[u8], path: &[u8], restart: bool) -> usize {
    #[cfg(verus_only)]
    proof! { assert(previous@.take(0) =~= path@.take(0)); }
    if restart {
        return 0;
    }
    let end = previous.len().min(path.len());
    let mut n = 0;
    #[cfg_attr(verus_only, verus_spec(
        invariant !restart, n <= end, end <= previous.len(), end <= path.len(),
            end == previous.len() || end == path.len(),
            previous@.take(n as int) == path@.take(n as int),
        decreases end - n,
    ))]
    while n < end && previous[n] == path[n] {
        #[cfg(verus_only)]
        proof! {
            assert(previous@.take(n + 1) =~= path@.take(n + 1));
        }
        n += 1;
    }
    n
}

#[cfg_attr(verus_only, verus_spec(ret =>
    ensures ret is Some,
        exists|n: int| #[trigger] shared(previous@, path@, restart, n) &&
            final(out)@ == (old(out)@ + varint::encoded(previous@.len() - n, 0) + path@.skip(n)).push(0),
))]
#[inline]
pub(super) fn write(out: &mut Vec<u8>, previous: &[u8], path: &[u8], restart: bool) -> Option<()> {
    let n = common(previous, path, restart);
    varint::encode(out, previous.len() - n, 0);
    let (_, suffix) = path.split_at_checked(n)?;
    out.extend_from_slice(suffix);
    out.push(0);
    Some(())
}
