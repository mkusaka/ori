//! Commit-graph OID fanout and midpoint-preserving lookup.
use std::cmp::Ordering;
#[cfg(verus_only)]
use vstd::prelude::*;

#[cfg(verus_only)]
verus! {
    pub(super) open spec fn lower(f: Seq<u32>, bucket: int) -> int {
        if bucket == 0 { 0 } else { f[bucket-1] as int }
    }

    pub(super) open spec fn row(bytes: Seq<u8>, w: int, i: int) -> Seq<u8> {
        bytes.subrange(i*w, (i+1)*w)
    }

    #[verifier::opaque]
    pub(super) open spec fn scalar(bytes: Seq<u8>, w: int, cmp: spec_fn(Seq<u8>) -> Ordering,
        lo: int, hi: int) -> Option<usize>
        decreases hi-lo,
    {
        if lo >= hi { None } else {
            let m = lo + (hi-lo)/2;
            match cmp(row(bytes, w, m)) {
                Ordering::Equal => Some(m as usize),
                Ordering::Less => scalar(bytes, w, cmp, m+1, hi),
                Ordering::Greater => scalar(bytes, w, cmp, lo, m),
            }
        }
    }

    #[verifier::prophetic]
    pub(super) open spec fn reads<'a, W: Fn(usize,usize) -> Option<&'a [u8]>,
        R: Fn(usize) -> Option<&'a [u8]>, C: Fn(&[u8]) -> Ordering>(
        window: W, single: R, compare: C, bytes: Seq<u8>, w: int, cmp: spec_fn(Seq<u8>) -> Ordering,
        a: int, b: int) -> bool {
        &&& w == 20 || w == 32
        &&& b*w <= bytes.len() <= usize::MAX
        &&& forall|l: usize, h: usize| a <= l < h <= b ==> #[trigger] window.requires((l,h))
        &&& forall|l: usize, h: usize, r: Option<&'a [u8]>| a <= l < h <= b &&
            #[trigger] window.ensures((l,h), r) && r is Some ==> r->Some_0@ == bytes.subrange(l*w,h*w)
        &&& forall|i: usize| a <= i < b ==> #[trigger] single.requires((i,))
        &&& forall|i: usize, r: Option<&'a [u8]>| a <= i < b && #[trigger] single.ensures((i,), r)
            ==> r is Some && r->Some_0@ == row(bytes, w, i as int)
        &&& forall|s: &[u8]| s@.len() == w ==> #[trigger] compare.requires((s,))
        &&& forall|s: &[u8], o: Ordering| s@.len() == w && #[trigger] compare.ensures((s,), o) ==> o == cmp(s@)
    }
}

#[cfg_attr(verus_only, verus_spec(ret =>
    requires fanout@.len() == 256,
        forall|i: usize| i < 256 ==> #[trigger] read.requires((i,)),
        forall|i: usize, r: Option<u32>| i < 256 && #[trigger] read.ensures((i,), r) ==> r == Some(fanout@[i as int]),
    ensures ret is Some, ret->Some_0.0 == lower(fanout@, byte as int), ret->Some_0.1 == fanout@[byte as int],
))]
#[inline]
pub(super) fn bucket(
    byte: u8,
    read: impl Fn(usize) -> Option<u32>,
    #[cfg(verus_only)] fanout: Ghost<Seq<u32>>,
) -> Option<(usize, usize)> {
    let i = usize::from(byte);
    let low = if i == 0 { 0 } else { read(i - 1)? as usize };
    Some((low, read(i)? as usize))
}

#[cfg_attr(verus_only, verus_spec(ret =>
    ensures ret == (cursor <= end <= count),
))]
#[inline]
pub(super) fn valid(cursor: usize, end: usize, count: usize) -> bool {
    cursor <= end && end <= count
}

#[cfg_attr(verus_only, verus_spec(ret =>
    ensures ret == (id@.len() > 0 && id@[0] == bucket),
))]
#[inline]
pub(super) fn belongs(id: &[u8], bucket: usize) -> bool {
    !id.is_empty() && usize::from(id[0]) == bucket
}

#[cfg_attr(verus_only, verus_spec(ret =>
    requires previous is Some ==> compare.requires((previous->Some_0, id)),
    ensures ret ==> id@.len() > 0 && id@[0] == bucket,
        ret && previous is Some ==> compare.ensures((previous->Some_0, id), Ordering::Less),
        !ret && id@.len() > 0 && id@[0] == bucket ==> previous is Some && (
            compare.ensures((previous->Some_0, id), Ordering::Equal) ||
            compare.ensures((previous->Some_0, id), Ordering::Greater)),
))]
#[inline]
pub(super) fn accept(
    previous: Option<&[u8]>,
    id: &[u8],
    bucket: usize,
    compare: impl Fn(&[u8], &[u8]) -> Ordering,
) -> bool {
    if !belongs(id, bucket) {
        return false;
    }
    match previous {
        None => true,
        Some(prev) => matches!(compare(prev, id), Ordering::Less),
    }
}

#[cfg_attr(verus_only, verus_spec(ret =>
    requires start <= end, reads(window, single, compare, bytes@, width as int, cmp@, start as int, end as int),
    ensures ret == scalar(bytes@, width as int, cmp@, start as int, end as int),
))]
#[inline]
pub(super) fn locate<'a>(
    start: usize,
    end: usize,
    width: usize,
    window: impl Fn(usize, usize) -> Option<&'a [u8]>,
    single: impl Fn(usize) -> Option<&'a [u8]>,
    compare: impl Fn(&[u8]) -> Ordering,
    #[cfg(verus_only)] bytes: Ghost<Seq<u8>>,
    #[cfg(verus_only)] cmp: Ghost<FnSpec<(Seq<u8>,), Ordering>>,
) -> Option<usize> {
    let mut low = start;
    let mut high = end;
    let mut cached: Option<(usize, &[u8])> = None;
    #[cfg_attr(verus_only, verus_spec(
        invariant start <= low <= high <= end,
            reads(window, single, compare, bytes@, width as int, cmp@, start as int, end as int),
            scalar(bytes@, width as int, cmp@, start as int, end as int)
                == scalar(bytes@, width as int, cmp@, low as int, high as int),
            cached is Some ==> {
                let (base, rows) = cached->Some_0;
                &&& base <= low
                &&& high*width <= base*width + rows@.len()
                &&& base*width + rows@.len() <= bytes@.len()
                &&& rows@ == bytes@.subrange(base*width, base*width + rows@.len())
            },
        decreases high-low,
    ))]
    while low < high {
        let mid = low.checked_add((high - low) / 2)?;
        if cached.is_none() && high - low > 1 {
            let rows = window(low, high);
            if let Some(rows) = rows {
                cached = Some((low, rows));
            }
        }
        let candidate = if let Some((base, rows)) = cached {
            let offset = mid.checked_sub(base)?.checked_mul(width)?;
            let (_, tail) = rows.split_at_checked(offset)?;
            let (id, _) = tail.split_at_checked(width)?;
            #[cfg(verus_only)]
            proof! { assert(id@ =~= row(bytes@, width as int, mid as int)); }
            id
        } else {
            single(mid)?
        };
        #[cfg(verus_only)]
        proof! {
            assert(scalar(bytes@, width as int, cmp@, low as int, high as int) == match cmp@(candidate@) {
                Ordering::Equal => Some(mid),
                Ordering::Less => scalar(bytes@, width as int, cmp@, mid+1, high as int),
                Ordering::Greater => scalar(bytes@, width as int, cmp@, low as int, mid as int),
            }) by { reveal_with_fuel(scalar, 2); }
        }
        match compare(candidate) {
            Ordering::Equal => return Some(mid),
            Ordering::Less => low = mid.checked_add(1)?,
            Ordering::Greater => high = mid,
        }
    }
    #[cfg(verus_only)]
    proof! { reveal(scalar); }
    None
}
