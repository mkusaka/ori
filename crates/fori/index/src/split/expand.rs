//! The merged v4 predecessor can borrow from either immutable input index.
use super::{Flags, StatData, forward, merge, row};
use crate::{dispatch::Extension, stat_words};
#[cfg(verus_only)]
use vstd::prelude::*;

#[cfg_attr(verus_only, verus_verify)]
pub(super) struct Plain<'a> {
    pub(super) bytes: Vec<u8>,
    pub(super) previous: &'a [u8],
    pub(super) version: u32,
    pub(super) count: u32,
}

#[cfg_attr(verus_only, verus_spec(ret =>
    ensures ret.version == version, ret.count == 0, ret.previous@.len() == 0,
        ret.bytes@.len() == 12, ret.bytes@.take(4) == seq![b'D', b'I', b'R', b'C'],
))]
#[inline]
pub(super) fn start<'a>(version: u32) -> Plain<'a> {
    let mut bytes = Vec::with_capacity(12);
    bytes.extend_from_slice(&[b'D', b'I', b'R', b'C', 0, 0, 0, 0, 0, 0, 0, 0]);
    #[cfg(verus_only)]
    proof! { assert(bytes@.take(4) =~= seq![b'D', b'I', b'R', b'C']); }
    Plain { bytes, previous: b"", version, count: 0 }
}

#[cfg_attr(verus_only, verus_spec(ret =>
    requires stage <= 3,
    ensures ret is Some <==> path@.len() > 0 && old(out).count < u32::MAX,
        ret is None ==> *final(out) == *old(out),
        ret is Some ==> {
            let start = old(out).bytes@.len() as int;
            let width = row::width(id@, flags);
            let end = start + width;
            let bytes = final(out).bytes@;
            let compressed = old(out).version == 4;
            &&& final(out).count == old(out).count + 1
            &&& final(out).version == if old(out).version == 2 && (flags.intent_to_add || flags.skip_worktree) {
                3u32
            } else { old(out).version }
            &&& final(out).previous == path
            &&& bytes.len() >= end && bytes.take(start) == old(out).bytes@
            &&& row::header(bytes.subrange(start, end), stat, id@, flags, stage, path@.len() as usize)
            &&& row::name(bytes.skip(end), width, path@, if compressed { Some((old(out).previous, false)) } else { None })
        },
))]
#[inline]
pub(super) fn append<'a>(
    out: &mut Plain<'a>,
    stat: (StatData, u32),
    id: &[u8],
    flags: Flags,
    stage: u8,
    path: &'a [u8],
) -> Option<()> {
    let (version, count) =
        merge::header(out.version, out.count, path.is_empty(), flags.intent_to_add, flags.skip_worktree)?;
    let v4 = (version == 4).then_some((out.previous, false));
    row::write(&mut out.bytes, stat, id, flags, stage, path, v4)?;
    out.previous = path;
    out.version = version;
    out.count = count;
    Some(())
}

#[cfg_attr(verus_only, verus_spec(ret =>
    requires forall|i: int| 0 <= i < rows@.len() ==> {
        let r = #[trigger] rows@[i];
        8 <= r.payload.start <= r.payload.end <= source@.len()
    },
    ensures ret is Some <==> consumed == expected && old(out).bytes@.len() >= 12,
        final(out).previous == old(out).previous, final(out).version == old(out).version,
        final(out).count == old(out).count,
        ret is None ==> final(out).bytes@ == old(out).bytes@,
        ret is Some ==> {
            let before = old(out).bytes@;
            let after = final(out).bytes@;
            &&& after.len() >= before.len()
            &&& after.take(4) == before.take(4)
            &&& stat_words::be(after, 4) == old(out).version
            &&& stat_words::be(after, 8) == old(out).count
            &&& after.subrange(12, before.len() as int) == before.skip(12)
            &&& after.skip(before.len() as int) == forward::kept(rows@, source@, rows@.len() as int, true)
        },
))]
#[inline]
pub(super) fn finish(
    out: &mut Plain<'_>,
    consumed: usize,
    expected: usize,
    rows: &[Extension],
    source: &[u8],
) -> Option<()> {
    if consumed != expected {
        return None;
    }
    let header = out.bytes.get_mut(..12)?;
    header[4..8].copy_from_slice(&stat_words::bytes(out.version));
    header[8..12].copy_from_slice(&stat_words::bytes(out.count));
    forward::copy::<true>(rows, source, &mut out.bytes)
}
