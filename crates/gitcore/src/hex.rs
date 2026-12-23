//! Hexadecimal conversion. Ported from hex.c and hex-ll.c.

use crate::hash::{HASH_ALGOS, HashAlgo, MAX_RAWSZ, ObjectId};

pub fn hexval(c: u8) -> Option<u8> {
    match c {
        b'0'..=b'9' => Some(c - b'0'),
        b'a'..=b'f' => Some(c - b'a' + 10),
        b'A'..=b'F' => Some(c - b'A' + 10),
        _ => None,
    }
}

/// Decodes the first two characters of `s`.
pub fn hex2chr(s: &[u8]) -> Option<u8> {
    Some(hexval(*s.first()?)? << 4 | hexval(*s.get(1)?)?)
}

/// Decodes `out.len()` bytes from the start of `hex`; false if malformed. As
/// upstream, `out` then has the bytes before the malformed ones.
pub fn hex_to_bytes(out: &mut [u8], hex: &[u8]) -> bool {
    let enough = hex.len() >= 2 * out.len();
    out.iter_mut().zip(hex.as_chunks::<2>().0).all(|(o, h)| hex2chr(h).map(|v| *o = v).is_some()) && enough
}

/// `get_oid_hex_algop()`: parses a leading object name; trailing data is
/// ignored.
pub fn get_oid_hex(hex: &[u8], algo: HashAlgo) -> Option<ObjectId> {
    let mut raw = [0; MAX_RAWSZ];
    hex_to_bytes(&mut raw[..algo.rawsz()], hex).then(|| ObjectId::from_raw(&raw, algo))
}

/// `parse_oid_hex_algop()`: also returns the rest of the input.
pub fn parse_oid_hex(hex: &[u8], algo: HashAlgo) -> Option<(ObjectId, &[u8])> {
    get_oid_hex(hex, algo).map(|oid| (oid, &hex[algo.hexsz()..]))
}

/// `get_oid_hex_any()`: tries the longest algorithm first.
pub fn get_oid_hex_any(hex: &[u8]) -> Option<ObjectId> {
    HASH_ALGOS.into_iter().rev().find_map(|a| get_oid_hex(hex, a))
}

pub fn to_hex<'a>(raw: &[u8], buf: &'a mut [u8]) -> &'a str {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    for (o, &v) in buf.as_chunks_mut::<2>().0.iter_mut().zip(raw) {
        o[0] = HEX[usize::from(v >> 4)];
        o[1] = HEX[usize::from(v & 15)];
    }
    std::str::from_utf8(&buf[..2 * raw.len()]).expect("hex digits are ASCII")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip_and_rejection() {
        for algo in HASH_ALGOS {
            let s = algo.empty_tree().to_string();
            assert_eq!(get_oid_hex(s.as_bytes(), algo).as_ref(), Some(algo.empty_tree()));
            assert!(get_oid_hex(&s.as_bytes()[1..], algo).is_none());
        }
        assert!(hex2chr(b"g0").is_none());
    }
}
