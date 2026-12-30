//! Expand only the bounded word region of a bitmap frame.
use super::marker;
#[cfg(verus_only)]
use vstd::prelude::*;

#[cfg(verus_only)]
verus! {
    #[verifier::prophetic]
    pub(super) open spec fn decoded<F: Fn(&[u8]) -> Option<u64>>(read: F, bytes: Seq<u8>, word: u64) -> bool {
        exists|s: &[u8]| s@ == bytes && #[trigger] read.ensures((s,), Some(word))
    }

    #[verifier::prophetic]
    pub(super) open spec fn appended<F: Fn(&[u8]) -> Option<u64>>(read: F, before: Seq<u64>, after: Seq<u64>,
        end: int, fill: u64, bytes: Seq<u8>, used: int) -> bool {
        &&& after.len() == end + used / 8
        &&& after.take(before.len() as int) =~= before
        &&& forall|i: int| before.len() <= i < end ==> #[trigger] after[i] == fill
        &&& forall|i: int| 0 <= i < used / 8 ==>
            decoded(read, bytes.subrange(8 * i, 8 * i + 8), #[trigger] after[end + i])
    }

    #[verifier::prophetic]
    pub(super) open spec fn block<F: Fn(&[u8]) -> Option<u64>>(read: F, input: Seq<u8>, offset: int, used: int,
        control: u64, prior: Seq<u64>, prev: int, out: Seq<u64>) -> bool {
        let end = prior.len() + ((control >> 1) & 0xffff_ffff) as int;
        let fill = if control & 1 == 0 { 0u64 } else { u64::MAX };
        &&& offset == 0 || 0 <= 8 * prev < offset
        &&& decoded(read, input.subrange(offset, offset + 8), control)
        &&& used == offset + 8 + 8 * (control >> 33) as int
        &&& appended(read, prior, out, end, fill, input.subrange(offset + 8, used), used - offset - 8)
    }

    #[verifier::prophetic]
    pub(super) open spec fn stream<F: Fn(&[u8]) -> Option<u64>>(read: F, input: Seq<u8>, used: int,
        out: Seq<u64>, position: int) -> bool
        decreases used,
    {
        if used == 0 { out.len() == 0 }
        else {
            let offset = 8 * position;
            0 <= offset < used <= input.len() && exists|control: u64, prior: Seq<u64>, prev: int| {
                &&& #[trigger] block(read, input, offset, used, control, prior, prev, out)
                &&& stream(read, input, offset, prior, prev)
            }
        }
    }
}

#[cfg_attr(verus_only, verus_spec(ret =>
    requires old(out)@.len() <= end, bytes@.len() % 8 == 0,
        end + bytes@.len() / 8 <= usize::MAX,
        forall|s: &[u8]| s@.len() == 8 ==> #[trigger] read.requires((s,)),
    ensures bytes@.len() == 0 ==> ret is Some,
        ret is Some ==> appended(*read, old(out)@, final(out)@, end as int, fill, bytes@, bytes@.len() as int),
))]
#[inline]
fn append<F: Fn(&[u8]) -> Option<u64>>(
    out: &mut Vec<u64>,
    end: usize,
    fill: u64,
    bytes: &[u8],
    read: &F,
) -> Option<()> {
    out.resize(end, fill);
    let mut rest = bytes;
    #[cfg_attr(verus_only, verus_spec(
        invariant
            old(out)@.len() <= end,
            rest@.len() <= bytes@.len(), rest@.len() % 8 == 0, bytes@.len() % 8 == 0,
            rest@ == bytes@.skip(bytes@.len() - rest@.len()),
            appended(*read, old(out)@, out@, end as int, fill, bytes@, bytes@.len() - rest@.len()),
            forall|s: &[u8]| s@.len() == 8 ==> #[trigger] read.requires((s,)),
        decreases rest@.len(),
    ))]
    while !rest.is_empty() {
        let (word, tail) = rest.split_at_checked(8)?;
        let value = read(word)?;
        #[cfg(verus_only)]
        proof! {
            let used = bytes@.len() - rest@.len();
            assert(word@ =~= bytes@.subrange(used, used + 8));
            assert(decoded(*read, word@, value));
            assert(used % 8 == 0);
            assert(out@.len() == end + used / 8);
            assert(tail@ =~= bytes@.skip(used + 8));
        }
        out.push(value);
        rest = tail;
    }
    Some(())
}

#[cfg_attr(verus_only, verus_spec(ret =>
    requires input@.len() == words * 8, words > 0,
        forall|s: &[u8]| s@.len() == 8 ==> #[trigger] read.requires((s,)),
    ensures bits == 0 && last + 1 == words &&
        (forall|s: &[u8], r: Option<u64>| s@.len() == 8 && #[trigger] read.ensures((s,), r) ==> r == Some(0u64))
        ==> ret is Some,
        ret is Some ==> stream(read, input@, input@.len() as int, (ret->Some_0)@, last as int) &&
        last < words && (ret->Some_0)@.len() == (bits + 63) / 64 &&
        (bits % 64 == 0 || (ret->Some_0)@.last() >> (bits % 64) == 0),
))]
#[inline]
pub(super) fn expand(
    input: &[u8],
    words: usize,
    bits: usize,
    last: usize,
    read: impl Fn(&[u8]) -> Option<u64>,
) -> Option<Vec<u64>> {
    let capacity = marker::capacity(bits);
    let mut out = Vec::new();
    let mut encoded = input;
    let mut position = 0;
    #[cfg_attr(verus_only, verus_spec(
        invariant
            words > 0, input@.len() == words * 8, encoded@.len() <= words * 8, encoded@.len() % 8 == 0,
            encoded@ == input@.skip(input@.len() - encoded@.len()),
            stream(read, input@, input@.len() - encoded@.len(), out@, position as int),
            encoded@.len() == input@.len() || 8 * position < input@.len() - encoded@.len(),
            position < words, out@.len() <= capacity, capacity == (bits + 63) / 64,
            (forall|s: &[u8], r: Option<u64>| s@.len() == 8 && #[trigger] read.ensures((s,), r) ==> r == Some(0u64))
                ==> encoded@.len() == input@.len() || 8 * (position + 1) == input@.len() - encoded@.len(),
            forall|s: &[u8]| s@.len() == 8 ==> #[trigger] read.requires((s,)),
        decreases encoded@.len(),
    ))]
    while !encoded.is_empty() {
        let current = words - encoded.len() / 8;
        let (head, rest) = encoded.split_at_checked(8)?;
        let control = read(head)?;
        #[cfg(verus_only)]
        proof! {
            assert(control == 0 ==> (control >> 33) == 0 && ((control >> 1) & 0xffff_ffff) == 0) by (bit_vector);
        }
        let (end, fill, literals, next) = marker::decode(control, out.len(), capacity, rest)?;
        #[cfg(verus_only)]
        proof! {
            let offset = 8 * current;
            let used = input@.len() - next@.len();
            assert(head@ =~= input@.subrange(offset, offset + 8));
            assert(decoded(read, input@.subrange(offset, offset + 8), control));
            assert(stream(read, input@, offset, out@, position as int));
            assert(literals@ =~= input@.subrange(offset + 8, used));
            assert(next@ =~= input@.skip(used));
        }
        append(&mut out, end, fill, literals, &read)?;
        #[cfg(verus_only)]
        proof! {
            let used = input@.len() - next@.len();
            assert(used == 8 * current + 8 + 8 * (control >> 33) as int);
            let prior = out@.take(end - ((control >> 1) & 0xffff_ffff) as int);
            assert(stream(read, input@, 8 * current, prior, position as int));
            assert(appended(read, prior, out@, end as int, fill, literals@, literals@.len() as int));
            assert(block(read, input@, 8 * current, used, control, prior, position as int, out@));
            assert(stream(read, input@, used, out@, current as int));
        }
        position = current;
        encoded = next;
    }
    if !marker::complete(position, last, &out, bits) {
        return None;
    }
    Some(out)
}
