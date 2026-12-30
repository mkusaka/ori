//! Carry only extensions independent of the old entry layout and shared base.
use crate::dispatch::Extension;
#[cfg(verus_only)]
use vstd::prelude::*;

#[cfg(verus_only)]
verus! {
    pub(super) open spec fn stale(tag: [u8; 4], expand: bool) -> bool {
        ||| expand && crate::dispatch::same(tag, [b'l', b'i', b'n', b'k'])
        ||| crate::dispatch::same(tag, [b'I', b'E', b'O', b'T'])
        ||| crate::dispatch::same(tag, [b'E', b'O', b'I', b'E'])
    }

    pub(super) open spec fn kept(rows: Seq<Extension>, bytes: Seq<u8>, n: int, expand: bool) -> Seq<u8>
        decreases n,
    {
        if n <= 0 { Seq::empty() }
        else {
            let row = rows[n - 1];
            let prior = kept(rows, bytes, n - 1, expand);
            if stale(row.tag, expand) { prior }
            else { prior + bytes.subrange(row.payload.start - 8, row.payload.end as int) }
        }
    }
}

#[cfg_attr(verus_only, verus_spec(ret =>
    requires forall|i: int| 0 <= i < rows@.len() ==> {
        let row = #[trigger] rows@[i];
        8 <= row.payload.start <= row.payload.end <= bytes@.len()
    },
    ensures ret is Some, final(out)@ == old(out)@ + kept(rows@, bytes@, rows@.len() as int, EXPAND),
))]
#[inline]
pub(super) fn copy<const EXPAND: bool>(rows: &[Extension], bytes: &[u8], out: &mut Vec<u8>) -> Option<()> {
    let mut i = 0;
    #[cfg_attr(verus_only, verus_spec(
        invariant
            i <= rows@.len(),
            out@ == old(out)@ + kept(rows@, bytes@, i as int, EXPAND),
            forall|j: int| 0 <= j < rows@.len() ==> {
                let row = #[trigger] rows@[j];
                8 <= row.payload.start <= row.payload.end <= bytes@.len()
            },
        decreases rows@.len() - i,
    ))]
    while i < rows.len() {
        let ext = &rows[i];
        match ext.tag {
            [b'E', b'O', b'I', b'E'] | [b'I', b'E', b'O', b'T'] => (),
            [b'l', b'i', b'n', b'k'] if EXPAND => (),
            _ => {
                let start = ext.payload.start.checked_sub(8)?;
                out.extend_from_slice(bytes.get(start..ext.payload.end)?);
            }
        }
        i += 1;
    }
    Some(())
}
