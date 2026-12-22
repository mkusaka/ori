//! Variable-length integers. Ported from varint.c.

/// Decodes an integer and advances `bufp` past it. Returns 0 without
/// advancing on overflow, or if the input ends within the integer (where C
/// would read out of bounds).
pub fn decode_varint(bufp: &mut &[u8]) -> u64 {
    let buf = *bufp;
    let mut val = 0u64;
    for (i, &c) in buf.iter().enumerate() {
        if i > 0 {
            val = val.wrapping_add(1);
            if val == 0 || val >> 57 != 0 {
                return 0; // overflow
            }
        }
        val = (val << 7) + u64::from(c & 127);
        if c & 128 == 0 {
            *bufp = &buf[i + 1..];
            return val;
        }
    }
    0
}

/// Appends the encoding of `value` to `buf`, if given; returns its length.
pub fn encode_varint(mut value: u64, buf: Option<&mut Vec<u8>>) -> usize {
    let mut varint = [0u8; 16];
    let mut pos = varint.len() - 1;
    varint[pos] = (value & 127) as u8;
    loop {
        value >>= 7;
        if value == 0 {
            break;
        }
        value -= 1;
        pos -= 1;
        varint[pos] = 128 | (value & 127) as u8;
    }
    if let Some(buf) = buf {
        buf.extend_from_slice(&varint[pos..]);
    }
    varint.len() - pos
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip() {
        for v in [0, 1, 127, 128, 129, 16511, 16512, u64::from(u32::MAX), u64::MAX - 1, u64::MAX] {
            let mut buf = Vec::new();
            assert_eq!(encode_varint(v, Some(&mut buf)), buf.len());
            assert_eq!(encode_varint(v, None), buf.len());
            buf.push(b'x');
            let mut p = &buf[..];
            assert_eq!(decode_varint(&mut p), v);
            assert_eq!(p, b"x");
        }
        let mut buf = Vec::new();
        encode_varint(128, Some(&mut buf));
        assert_eq!(buf, [0x80, 0x00]);
    }

    #[test]
    fn overflow_and_truncation() {
        for input in [&[0xff; 12][..], &[0x80]] {
            let mut p = input;
            assert_eq!(decode_varint(&mut p), 0);
            assert_eq!(p, input);
        }
    }
}
