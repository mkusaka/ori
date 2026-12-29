//! The three pieces of a compacted list and the cleanup set after publication.
#[cfg(verus_only)]
use vstd::prelude::*;

#[cfg_attr(verus_only, verus_spec(ret =>
    requires first <= last < names.len(),
    ensures
        ret.0@ == names@.subrange(0, first as int),
        ret.1 == replacement,
        ret.2@ == names@.subrange(last + 1, names.len() as int),
))]
pub(super) fn splice<'a, N>(
    names: &'a [N],
    first: usize,
    last: usize,
    replacement: &'a Option<N>,
) -> (&'a [N], &'a Option<N>, &'a [N]) {
    (&names[..first], replacement, &names[last + 1..])
}

#[cfg(verus_only)]
verus! {
pub open spec fn appended(prefix: Seq<u8>, names: Seq<Vec<u8>>, count: int) -> Seq<u8>
    decreases count,
{
    if count <= 0 { prefix } else {
        (appended(prefix, names, count - 1) + names[count - 1]@).push(10u8)
    }
}
}

/// Append each pending name to the old list, and disarm cleanup only on success.
#[cfg_attr(verus_only, verus_spec(ret =>
    requires forall|s: &[u8]| #[trigger] publish.requires((s,)),
    ensures
        final(list)@ == appended(old(list)@, old(pending)@, old(pending).len() as int),
        exists|s: &[u8]| s@ == final(list)@ && #[trigger] publish.ensures((s,), ret),
        if ret.is_ok() { final(pending).len() == 0 } else { final(pending)@ == old(pending)@ },
))]
pub(super) fn commit<E, F: FnOnce(&[u8]) -> Result<(), E>>(
    list: &mut Vec<u8>,
    pending: &mut Vec<Vec<u8>>,
    publish: F,
) -> Result<(), E> {
    let mut i = 0;
    #[cfg_attr(verus_only, verus_spec(
        invariant
            i <= pending.len(),
            pending@ == old(pending)@,
            list@ == appended(old(list)@, pending@, i as int),
        decreases pending.len() - i,
    ))]
    while i < pending.len() {
        list.extend_from_slice(&pending[i]);
        list.push(b'\n');
        i += 1;
    }
    publish(list)?;
    pending.clear();
    Ok(())
}
