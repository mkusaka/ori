mod header;
mod operand;
mod segment;
use fori_core::{Error, Result};

fn invalid() -> Error {
    Error::corrupt("invalid pack delta")
}

fn byte(input: &mut &[u8]) -> Result<u8> {
    let (&value, rest) = input.split_first().ok_or_else(invalid)?;
    *input = rest;
    Ok(value)
}

pub(super) fn sizes(input: &mut &[u8]) -> Result<(u64, u64)> {
    header::sizes(input).ok_or_else(invalid)
}

pub(super) fn apply(base: &[u8], mut input: &[u8], out: &mut Vec<u8>) -> Result<()> {
    let (source, target) = sizes(&mut input)?;
    if source != base.len() as u64 {
        return Err(invalid());
    }
    let target = usize::try_from(target).map_err(|_| invalid())?;
    out.clear();
    // Exact for what is kept as a base, and bounded against a forged size.
    out.try_reserve_exact(target.min(32 << 20)).map_err(|_| invalid())?;
    while !input.is_empty() {
        let op = byte(&mut input)?;
        let data = match op {
            0..=127 => {
                let (literal, rest) = segment::literal(input, op).ok_or_else(invalid)?;
                input = rest;
                literal
            }
            _ => {
                let (offset, count, rest) = operand::decode(input, segment::masks(op)).ok_or_else(invalid)?;
                input = rest;
                segment::copy(base, offset, count).ok_or_else(invalid)?
            }
        };
        if !segment::fits(out.len(), data.len(), target) {
            return Err(invalid());
        }
        // Grow only for bytes actually produced, not for an untrusted size declaration.
        out.try_reserve(data.len()).map_err(|_| invalid())?;
        out.extend_from_slice(data);
    }
    if out.len() != target {
        return Err(invalid());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn copy_insert_and_truncations() -> Result<()> {
        let delta = [5, 4, 0x91, 2, 3, 1, b'!'];
        let mut out = Vec::new();
        apply(b"hello", &delta, &mut out)?;
        assert_eq!(out, b"llo!");
        for n in 0..delta.len() {
            assert!(apply(b"hello", &delta[..n], &mut out).is_err());
        }
        Ok(())
    }

    #[test]
    fn sparse_copy_fields_consume_exactly_the_selected_bytes() {
        for op in 0x80u8..=0xff {
            // Distinct high-bit bytes catch reordering and accidental sign extension.
            let mut input = Vec::new();
            let mut expected = [0; 7];
            for (bit, slot) in expected.iter_mut().enumerate() {
                if op & (1 << bit) != 0 {
                    *slot = 0xf0 + bit as u8;
                    input.push(*slot);
                }
            }
            let masks = segment::masks(op);
            for n in 0..input.len() {
                assert_eq!(operand::decode(&input[..n], masks), None, "opcode {op:#x}, length {n}");
            }
            input.extend_from_slice(&[1, b'!']);
            let [a, b, c, d, e, f, g] = expected;
            let offset = u32::from_le_bytes([a, b, c, d]) as usize;
            let count = u32::from_le_bytes([e, f, g, 0]) as usize;
            assert_eq!(operand::decode(&input, masks), Some((offset, count, &[1, b'!'][..])), "opcode {op:#x}");
        }
    }

    #[test]
    fn omitted_copy_size_means_exactly_64k() -> Result<()> {
        let mut base = vec![0; 65537];
        base[1] = 1;
        base[65536] = 2;
        // Source 65537, target 65536, offset 1. Both omitted and explicit zero count mean 64 KiB.
        let mut delta = vec![0x81, 0x80, 4, 0x80, 0x80, 4, 0x81, 1];
        let mut out = Vec::new();
        apply(&base, &delta, &mut out)?;
        assert_eq!(out, &base[1..]);
        delta[6] = 0xf1;
        delta.extend_from_slice(&[0, 0, 0]);
        apply(&base, &delta, &mut out)?;
        assert_eq!(out, &base[1..]);
        // Only the third count byte follows the offset. It selects 0x010000, not one byte.
        delta[6] = 0xc1;
        delta.truncate(9);
        delta[8] = 1;
        apply(&base, &delta, &mut out)?;
        assert_eq!(out, &base[1..]);
        delta[8] = 2;
        assert!(apply(&base, &delta, &mut out).is_err());
        delta[8] = 1;
        delta[7] = 2;
        assert!(apply(&base, &delta, &mut out).is_err());
        assert!(out.is_empty());
        Ok(())
    }

    #[test]
    fn reject_overrun_before_appending_the_offending_bytes() {
        let mut out = Vec::new();
        for delta in [&[3, 3, 1, b'!', 0x90, 3][..], &[3, 3, 1, b'!', 3, b'a', b'b', b'c']] {
            assert!(apply(b"abc", delta, &mut out).is_err());
            assert_eq!(out, b"!");
        }
        assert!(!segment::fits(usize::MAX, 1, usize::MAX));
        assert!(segment::fits(usize::MAX - 1, 1, usize::MAX));
        assert_eq!(segment::copy(b"abc", usize::MAX, 1), None);
    }

    #[test]
    fn size_headers_stop_at_the_tenth_byte_even_on_overflow() -> Result<()> {
        // A maximal source and a non-minimal zero target leave the opcode untouched.
        let mut data = [0xff; 21];
        data[9] = 1;
        data[10..19].fill(0x80);
        data[19] = 0;
        let mut input = data.as_slice();
        assert_eq!(sizes(&mut input)?, (u64::MAX, 0));
        assert_eq!(input, &[0xff]);
        for n in 0..20 {
            let mut prefix = &data[..n];
            assert!(sizes(&mut prefix).is_err());
            assert!(prefix.is_empty());
        }
        for last in [2, 127, 128, 255] {
            data[19] = last;
            let mut input = data.as_slice();
            assert!(sizes(&mut input).is_err());
            assert_eq!(input, &[0xff]);
            let mut input = &data[10..];
            assert!(sizes(&mut input).is_err());
            assert_eq!(input, &[0xff]);
        }
        Ok(())
    }

    #[test]
    fn malformed_commands_and_sizes() {
        for bad in [&[0xff; 11][..], &[0, 0, 0], &[0, 1, 0x90, 1], &[0, 0, 1, 1], &[0, 1]] {
            assert!(apply(b"", bad, &mut Vec::new()).is_err());
        }
    }
}
