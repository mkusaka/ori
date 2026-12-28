use fori_core::{Error, Result};

fn invalid() -> Error {
    Error::corrupt("invalid pack delta")
}

fn byte(input: &mut &[u8]) -> Result<u8> {
    let (&value, rest) = input.split_first().ok_or_else(invalid)?;
    *input = rest;
    Ok(value)
}

fn size(input: &mut &[u8]) -> Result<u64> {
    let mut value = 0;
    for shift in (0..64).step_by(7) {
        let part = byte(input)?;
        if shift == 63 && part > 1 {
            return Err(invalid());
        }
        value |= u64::from(part & 127) << shift;
        if part < 128 {
            return Ok(value);
        }
    }
    Err(invalid())
}

pub(super) fn sizes(input: &mut &[u8]) -> Result<(u64, u64)> {
    Ok((size(input)?, size(input)?))
}

// A copy opcode selects which little-endian bytes of the offset and count follow.
fn field(input: &mut &[u8], mask: u8) -> Result<usize> {
    let mut value = 0;
    for i in 0..4 {
        if mask & (1 << i) != 0 {
            value |= usize::from(byte(input)?) << (8 * i);
        }
    }
    Ok(value)
}

pub(super) fn apply(base: &[u8], mut input: &[u8], out: &mut Vec<u8>) -> Result<()> {
    let (source, target) = sizes(&mut input)?;
    if source != base.len() as u64 {
        return Err(invalid());
    }
    let target = usize::try_from(target).map_err(|_| invalid())?;
    out.clear();
    while !input.is_empty() {
        let op = byte(&mut input)?;
        let data = match op {
            0 => return Err(invalid()),
            1..=127 => {
                let (literal, rest) = input.split_at_checked(usize::from(op)).ok_or_else(invalid)?;
                input = rest;
                literal
            }
            _ => {
                let offset = field(&mut input, op & 15)?;
                let count = field(&mut input, (op >> 4) & 7)?;
                let count = if count == 0 { 65536 } else { count };
                base.get(offset..).and_then(|tail| tail.get(..count)).ok_or_else(invalid)?
            }
        };
        if out.len().checked_add(data.len()).is_none_or(|n| n > target) {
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
    fn malformed_commands_and_sizes() {
        for bad in [&[0xff; 11][..], &[0, 0, 0], &[0, 1, 0x90, 1], &[0, 0, 1, 1], &[0, 1]] {
            assert!(apply(b"", bad, &mut Vec::new()).is_err());
        }
    }
}
