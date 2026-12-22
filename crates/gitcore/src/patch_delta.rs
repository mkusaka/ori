/*
 * patch-delta.c:
 * recreate a buffer from a source and the delta produced by diff-delta.c
 *
 * (C) 2005 Nicolas Pitre <nico@fluxnic.net>
 *
 * This code is free software; you can redistribute it and/or modify
 * it under the terms of the GNU General Public License version 2 as
 * published by the Free Software Foundation.
 */

//! Delta application. Ported from patch-delta.c and delta.h.

/// the smallest possible delta size is 4 bytes
pub const DELTA_SIZE_MIN: usize = 4;

/// This must be called twice on the delta data buffer, first to get the
/// expected source buffer size, and again to get the target buffer size.
///
/// C reads one byte past the end if there is no data left, which is a NUL in
/// Git's buffers; `pos` ends up past the end in this case.
pub fn get_delta_hdr_size(delta: &[u8], pos: &mut usize) -> usize {
    let mut size = 0;
    let mut i = 0;
    loop {
        let cmd = usize::from(delta.get(*pos).copied().unwrap_or(0));
        *pos += 1;
        let bits = cmd & 0x7f;
        if i >= usize::BITS || (bits << i) >> i != bits {
            die!("size_t overflow: {bits} << {i}");
        }
        size |= bits << i;
        i += 7;
        if cmd & 0x80 == 0 || *pos >= delta.len() {
            return size;
        }
    }
}

/// Recreates the target buffer given the source buffer and delta data.
/// Corrupt instructions are reported and yield `None`.
pub fn patch_delta(src: &[u8], delta: &[u8]) -> Option<Vec<u8>> {
    if delta.len() < DELTA_SIZE_MIN {
        return None;
    }

    let mut pos = 0;

    // make sure the orig file size matches what we expect
    if get_delta_hdr_size(delta, &mut pos) != src.len() {
        return None;
    }

    // now the result size
    let mut size = get_delta_hdr_size(delta, &mut pos);
    let mut out = Vec::new();
    if out.try_reserve_exact(size).is_err() {
        die!("Out of memory, malloc failed (tried to allocate {} bytes)", size.saturating_add(1));
    }

    let gone_wild = || {
        error!("delta replay has gone wild");
        None
    };

    while let Some(&cmd) = delta.get(pos) {
        pos += 1;
        if cmd & 0x80 != 0 {
            let (mut cp_off, mut cp_size) = (0usize, 0usize);
            for (bit, shift) in [(0x01, 0), (0x02, 8), (0x04, 16), (0x08, 24)] {
                if cmd & bit != 0 {
                    let Some(&byte) = delta.get(pos) else {
                        return gone_wild();
                    };
                    cp_off |= usize::from(byte) << shift;
                    pos += 1;
                }
            }
            for (bit, shift) in [(0x10, 0), (0x20, 8), (0x40, 16)] {
                if cmd & bit != 0 {
                    let Some(&byte) = delta.get(pos) else {
                        return gone_wild();
                    };
                    cp_size |= usize::from(byte) << shift;
                    pos += 1;
                }
            }
            if cp_size == 0 {
                cp_size = 0x10000;
            }
            if cp_off + cp_size > src.len() || cp_size > size {
                return gone_wild();
            }
            out.extend_from_slice(&src[cp_off..cp_off + cp_size]);
            size -= cp_size;
        } else if cmd != 0 {
            let cmd = usize::from(cmd);
            if cmd > size || cmd > delta.len() - pos {
                return gone_wild();
            }
            out.extend_from_slice(&delta[pos..pos + cmd]);
            pos += cmd;
            size -= cmd;
        } else {
            // cmd == 0 is reserved for future encoding
            // extensions. In the mean time we must fail when
            // encountering them (might be data corruption).
            error!("unexpected delta opcode 0");
            return None;
        }
    }

    // sanity check
    if pos != delta.len() || size != 0 {
        return gone_wild();
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The deltas of t5303-pack-corruption-resilience.sh.
    #[test]
    fn corrupt_deltas_are_rejected() {
        assert_eq!(patch_delta(b"", b"\0\x01\x01X").as_deref(), Some(&b"X"[..]));
        // too many literal bytes
        assert_eq!(patch_delta(b"", b"\0\x01\x02XX"), None);
        // too many copied bytes
        assert_eq!(patch_delta(b"base", b"\x04\x01\x91\0\x02"), None);
        // too few literal bytes
        assert_eq!(patch_delta(b"", b"\0\x02\x02X"), None);
        // too few bytes in base
        assert_eq!(patch_delta(b"", b"\0\x01\x91\0\x01"), None);
        // truncated copy parameters
        assert_eq!(patch_delta(b"base", b"\x04\x02\x01X\x91"), None);
        // trailing garbage literal, copy and opcode
        assert_eq!(patch_delta(b"", b"\0\x01\x01X\x01"), None);
        assert_eq!(patch_delta(b"base", b"\x04\x01\x01X\x91\0\x01"), None);
        assert_eq!(patch_delta(b"", b"\0\x01\x01X\0"), None);
    }

    #[test]
    fn header_may_end_with_the_data() {
        assert_eq!(patch_delta(&[0; 16384], b"\x80\x80\x81\0"), None);
        let mut pos = 0;
        assert_eq!(get_delta_hdr_size(b"\xff\x01", &mut pos), 0xff);
        assert_eq!((get_delta_hdr_size(b"\xff\x01", &mut pos), pos), (0, 3));
    }
}
