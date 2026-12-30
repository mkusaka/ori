//! Keep the selected base and its delta together across rollover.
#[cfg(verus_only)]
use vstd::prelude::*;

#[cfg_attr(verus_only, verus_verify)]
pub(super) struct Changes {
    pub(super) deleted: Vec<u64>,
    pub(super) replaced: Vec<u64>,
    pub(super) replacements: Vec<u8>,
    pub(super) additions: Vec<u8>,
    pub(super) count: u32,
    pub(super) added: u32,
    pub(super) previous: Vec<u8>,
}

#[cfg(verus_only)]
verus! {
    pub(super) open spec fn empty(c: Changes) -> bool {
        &&& c.deleted@.len() == 0 && c.replaced@.len() == 0
        &&& c.replacements@.len() == 0 && c.additions@.len() == 0
        &&& c.count == 0 && c.added == 0 && c.previous@.len() == 0
    }

    pub(super) open spec fn rows(s: Seq<u8>, version: u32, c: Changes) -> bool {
        &&& s.len() == 12 + c.replacements@.len() + c.additions@.len()
        &&& s.take(4) == seq![b'D', b'I', b'R', b'C']
        &&& crate::frame::be(s, 4) == version && crate::frame::be(s, 8) == c.count
        &&& s.skip(12) == c.replacements@ + c.additions@
    }

    pub(super) open spec fn linked(s: Seq<u8>, link: Seq<u8>) -> bool {
        &&& s.len() >= 8 && s.take(4) == seq![b'l', b'i', b'n', b'k']
        &&& crate::frame::be(s, 4) == link.len() && s.skip(8) == link
    }
}

#[cfg_attr(verus_only, verus_spec(ret => ensures empty(ret)))]
pub(super) fn new() -> Changes {
    Changes {
        deleted: Vec::new(),
        replaced: Vec::new(),
        replacements: Vec::new(),
        additions: Vec::new(),
        count: 0,
        added: 0,
        previous: Vec::new(),
    }
}

#[cfg_attr(verus_only, verus_spec(ret =>
    requires reuse is None ==> fresh.requires(()),
    ensures reuse is Some ==> *final(changes) == *old(changes) && ret == Ok((reuse->Some_0, None)),
        reuse is None ==> empty(*final(changes)) && match ret {
            Ok((id, Some(base))) => fresh.ensures((), Ok((id, base))),
            Ok((_, None)) => false,
            Err(e) => fresh.ensures((), Err(e)),
        },
))]
#[inline]
pub(super) fn resolve<I, B, E>(
    changes: &mut Changes,
    reuse: Option<I>,
    fresh: impl FnOnce() -> Result<(I, B), E>,
) -> Result<(I, Option<B>), E> {
    if let Some(id) = reuse {
        return Ok((id, None));
    }
    // Release the discarded buffers before allocating the full shared index.
    *changes = new();
    let (id, base) = fresh()?;
    Ok((id, Some(base)))
}

#[cfg_attr(verus_only, verus_spec(ret =>
    requires forall|n: u32| #[trigger] field.requires((n,)),
        forall|n: u32, b: [u8; 4]| #[trigger] field.ensures((n,), b) ==> crate::frame::be(b@, 0) == n,
    ensures ret is Some <==> link@.len() <= u32::MAX,
        ret is Some ==> ({
            let s = ret->Some_0@;
            let start = 12 + changes.replacements@.len() + changes.additions@.len();
            &&& s.len() == start + 8 + link@.len()
            &&& rows(s.take(start as int), version, *changes)
            &&& linked(s.skip(start as int), link@)
        }),
))]
#[inline(always)]
pub(super) fn entries(version: u32, changes: &Changes, link: &[u8], field: impl Fn(u32) -> [u8; 4]) -> Option<Vec<u8>> {
    let length = field(u32::try_from(link.len()).ok()?);
    let v = field(version);
    let n = field(changes.count);
    let header = [b'D', b'I', b'R', b'C', v[0], v[1], v[2], v[3], n[0], n[1], n[2], n[3]];
    // DIRC header, both row streams, then the link header and payload.
    let size = 20usize
        .saturating_add(changes.replacements.len())
        .saturating_add(changes.additions.len())
        .saturating_add(link.len());
    let mut out = Vec::with_capacity(size);
    out.extend_from_slice(&header);
    out.extend_from_slice(&changes.replacements);
    out.extend_from_slice(&changes.additions);
    #[cfg(verus_only)]
    proof! {
        assert(out@.take(4) =~= seq![b'D', b'I', b'R', b'C']);
        assert(out@.skip(12) =~= changes.replacements@ + changes.additions@);
    }
    append(&mut out, link, length);
    Some(out)
}

#[cfg_attr(verus_only, verus_spec(ret =>
    requires forall|v: Vec<u8>, map: &Vec<u64>| #[trigger] write.requires((v, map)),
    ensures (ret is Err && exists|v: Vec<u8>| v@ == id@ &&
            #[trigger] write.ensures((v, &changes.deleted), Err(ret->Err_0))) ||
        exists|v: Vec<u8>, first: Vec<u8>| v@ == id@ &&
            #[trigger] write.ensures((v, &changes.deleted), Ok(first)) &&
            write.ensures((first, &changes.replaced), ret),
))]
#[inline(always)]
pub(super) fn payload<E>(
    id: &[u8],
    changes: &Changes,
    write: impl Fn(Vec<u8>, &Vec<u64>) -> Result<Vec<u8>, E>,
) -> Result<Vec<u8>, E> {
    // Each bitmap needs at least 20 bytes, even for a fresh base.
    let mut out = Vec::with_capacity(id.len().saturating_add(40));
    out.extend_from_slice(id);
    let first = write(out, &changes.deleted)?;
    write(first, &changes.replaced)
}

#[cfg_attr(verus_only, verus_spec(
    requires crate::frame::be(n@, 0) == link@.len(),
    ensures final(out)@.len() == old(out)@.len() + 8 + link@.len() &&
            final(out)@.take(old(out)@.len() as int) == old(out)@ &&
            linked(final(out)@.skip(old(out)@.len() as int), link@),
))]
#[inline]
fn append(out: &mut Vec<u8>, link: &[u8], n: [u8; 4]) {
    #[cfg(verus_only)]
    let base = out.len();
    out.extend_from_slice(&[b'l', b'i', b'n', b'k', n[0], n[1], n[2], n[3]]);
    out.extend_from_slice(link);
    #[cfg(verus_only)]
    proof! {
        let s = out@.skip(base as int);
        assert(out@.take(base as int) =~= old(out)@);
        assert(s.take(4) =~= seq![b'l', b'i', b'n', b'k']);
        assert(s.skip(8) =~= link@);
    }
}
