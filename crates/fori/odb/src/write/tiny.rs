use fori_core::{Error, ObjectKind, Result};
use std::io::Write;

// At level one, short inputs with no possible back-reference only need the
// fixed literal alphabet. Avoid clearing a full dictionary for each of them.
pub(super) fn encode(kind: ObjectKind, data: &[u8], out: &mut impl Write) -> Result<bool> {
    if data.len() > 64 {
        return Ok(false);
    }
    let mut input = [0; 96];
    let mut cursor = std::io::Cursor::new(input.as_mut_slice());
    write!(cursor, "{} {}\0", kind.name(), data.len())
        .and_then(|()| cursor.write_all(data))
        .map_err(|_| Error::invalid("object header"))?;
    let n = cursor.position() as usize;
    let bytes = &input[..n];
    // A bucket collision is enough to defer to the regular compressor.
    let mut seen = [0u64; 16];
    for triple in bytes.windows(3) {
        let key = (usize::from(triple[0]) * 131 + usize::from(triple[1])) * 131 + usize::from(triple[2]);
        let bit = 1u64 << (key & 63);
        let slot = &mut seen[(key >> 6) & 15];
        if *slot & bit != 0 {
            return Ok(false);
        }
        *slot |= bit;
    }
    // RFC 1950 wrapper and RFC 1951 section 3.2.6. At most 96 literals;
    // both Adler sums fit u32 before reduction.
    let mut result = [0u8; 128];
    result[..2].copy_from_slice(&[0x78, 0x01]);
    let (mut pos, mut bits, mut pending) = (2usize, 3u32, 3u32);
    let (mut a, mut b) = (1u32, 0u32);
    for &byte in bytes {
        let value = u32::from(byte);
        a += value;
        b += a;
        let (code, width) = if byte < 144 { (48 + value, 8) } else { (256 + value, 9) };
        pending |= (code.reverse_bits() >> (32 - width)) << bits;
        bits += width;
        while bits >= 8 {
            result[pos] = pending as u8;
            pos += 1;
            pending >>= 8;
            bits -= 8;
        }
    }
    // End-of-block is seven zero bits.
    result[pos] = pending as u8;
    pos += (bits + 7).div_ceil(8) as usize;
    result[pos..pos + 4].copy_from_slice(&(((b % 65521) << 16) | a).to_be_bytes());
    out.write_all(&result[..pos + 4]).map_err(|e| Error::io("write loose object", "object", e))?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Read;
    #[test]
    fn fixed_literals_round_trip() -> Result<()> {
        for input in [b"".as_slice(), b"first\n", b"\xff\x80\x90\0", b"bench-new-123\n"] {
            let mut encoded = Vec::new();
            assert!(encode(ObjectKind::Blob, input, &mut encoded)?);
            let mut actual = Vec::new();
            crate::loose::Decoder::new(encoded.as_slice())
                .read_to_end(&mut actual)
                .map_err(|_| Error::corrupt("deflate"))?;
            let mut expected = format!("blob {}\0", input.len()).into_bytes();
            expected.extend_from_slice(input);
            assert_eq!(actual, expected);
        }
        assert!(!encode(ObjectKind::Blob, b"aaaaa", &mut Vec::new())?);
        Ok(())
    }
}
