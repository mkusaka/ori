//! Git's biased, most-significant-group-first encoding for v4 paths and UNTR.
#[cfg(verus_only)]
use vstd::prelude::*;

#[cfg(verus_only)]
verus! {
pub(super) open spec fn encoded(n: int, flag: int) -> Seq<u8>
    decreases n,
{
    let prefix = if n < 128 { Seq::empty() } else { encoded(n / 128 - 1, 128) };
    prefix.push((n % 128 + flag) as u8)
}

// Use mathematical integers until the representability check, including the bias.
pub(super) open spec fn parse(s: Seq<u8>, acc: int) -> (Option<usize>, Seq<u8>)
    decreases s.len(),
{
    if s.len() == 0 {
        (None, s)
    } else {
        let value = acc * 128 + s[0] as int % 128;
        let tail = s.skip(1);
        if value > usize::MAX || (s[0] >= 128 && value == usize::MAX) {
            (None, tail)
        } else if s[0] < 128 {
            (Some(value as usize), tail)
        } else {
            parse(tail, value + 1)
        }
    }
}
}

#[cfg_attr(verus_only, verus_spec(
    requires continuation == 0 || continuation == 128,
    ensures final(out)@ == old(out)@ + encoded(n as int, continuation as int),
    decreases n,
))]
pub(super) fn encode(out: &mut Vec<u8>, n: usize, continuation: u8) {
    if n >= 128 {
        encode(out, n / 128 - 1, 128);
    }
    let low = (n % 128) as u8;
    #[cfg(verus_only)]
    proof! {
        assert(low | continuation == add(low, continuation)) by (bit_vector)
            requires low < 128u8, continuation == 0u8 || continuation == 128u8;
    }
    out.push(low | continuation);
}

#[cfg_attr(verus_only, verus_spec(ret =>
    ensures (ret, (*final(data))@) == parse((*old(data))@, 0),
))]
#[inline]
pub(super) fn decode(data: &mut &[u8]) -> Option<usize> {
    let mut n = 0usize;
    #[cfg_attr(verus_only, verus_spec(
        invariant parse((*old(data))@, 0) == parse((*data)@, n as int),
        decreases (*data)@.len(),
    ))]
    loop {
        let (&byte, rest) = data.split_first()?;
        #[cfg(verus_only)]
        proof! {
            reveal_with_fuel(parse, 2);
            assert((byte & 127u8) == byte % 128u8) by (bit_vector);
        }
        *data = rest;
        n = n.checked_mul(128)?.checked_add(usize::from(byte & 127))?;
        if byte < 128 {
            return Some(n);
        }
        n = n.checked_add(1)?;
    }
}

#[test]
fn biased_groups_preserve_following_bytes_and_reject_overflow() {
    for (n, expected) in [
        (0, &[0][..]),
        (127, &[127]),
        (128, &[0x80, 0]),
        (255, &[0x80, 127]),
        (256, &[0x81, 0]),
        (16511, &[0xff, 127]),
        (16512, &[0x80, 0x80, 0]),
    ] {
        let mut bytes = vec![42];
        super::encode::varint(&mut bytes, n, 0);
        assert_eq!(&bytes[1..], expected);
        for end in 1..bytes.len() {
            let mut short = &bytes[1..end];
            assert!(super::decode::varint(&mut short).is_err());
            assert!(short.is_empty());
        }
        bytes.push(37);
        let mut data = &bytes[1..];
        assert_eq!(super::decode::varint(&mut data).ok(), Some(n));
        assert_eq!(data, &[37]);
    }
    let mut bytes = Vec::new();
    encode(&mut bytes, usize::MAX, 0);
    assert_eq!(decode(&mut bytes.as_slice()), Some(usize::MAX));
    // The continuation bias itself overflows, so do not consume the next byte.
    bytes.clear();
    encode(&mut bytes, usize::MAX, 128);
    bytes.push(0);
    let mut data = bytes.as_slice();
    assert_eq!(decode(&mut data), None);
    assert_eq!(data, &[0]);
    // A representable biased prefix can overflow on the next multiplication.
    bytes.clear();
    encode(&mut bytes, usize::MAX / 128, 128);
    bytes.extend_from_slice(&[0, 37]);
    let mut data = bytes.as_slice();
    assert_eq!(decode(&mut data), None);
    assert_eq!(data, &[37]);
}
