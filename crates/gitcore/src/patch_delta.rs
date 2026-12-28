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

mod apply;

pub use self::apply::DELTA_SIZE_MIN;
use self::apply::{BadDelta, SizeOverflow, apply, begin, hdr_size};
use crate::wrapper::xmallocz;

fn die_size_overflow(SizeOverflow { bits, shift }: SizeOverflow) -> ! {
    die!("size_t overflow: {bits} << {shift}")
}

/// This must be called twice on the delta data buffer, first to get the
/// expected source buffer size, and again to get the target buffer size.
///
/// C reads one byte past the end if there is no data left, which is a NUL in
/// Git's buffers; `pos` ends up past the end in this case.
pub fn get_delta_hdr_size(delta: &[u8], pos: &mut usize) -> usize {
    match hdr_size(delta, *pos) {
        Ok((size, next)) => {
            *pos = next;
            size
        }
        Err(overflow) => die_size_overflow(overflow),
    }
}

/// Recreates the target buffer given the source buffer and delta data.
/// Corrupt instructions are reported and yield `None`.
pub fn patch_delta(src: &[u8], delta: &[u8]) -> Option<Vec<u8>> {
    let (pos, size) = match begin(src, delta) {
        Ok(header) => header?,
        Err(overflow) => die_size_overflow(overflow),
    };
    let mut out = xmallocz(size);
    match apply(src, delta, pos, size, &mut out) {
        Ok(()) => return Some(out),
        Err(BadDelta::Wild) => error!("delta replay has gone wild"),
        Err(BadDelta::Opcode) => error!("unexpected delta opcode 0"),
    };
    None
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
