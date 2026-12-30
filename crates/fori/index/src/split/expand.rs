//! The merged v4 predecessor can borrow from either immutable input index.
use super::{Flags, StatData, merge, row};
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
