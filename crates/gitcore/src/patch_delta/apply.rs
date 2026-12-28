// This code is free software; you can redistribute it and/or modify
// it under the terms of the GNU General Public License version 2 as
// published by the Free Software Foundation.

//! The instructions of a delta. Ported from patch-delta.c and delta.h. compat/verify/delta.rs proves what the attributes for Verus
//! say, which other compilers do not see.

#[cfg(verus_only)]
use {
    crate::{applying, copy_offset, copy_size, gives, has_header, header_from, param_at, params, run},
    vstd::prelude::*,
};

#[cfg(verus_only)]
verus! { broadcast use crate::apply_laws; }

/// The bits of a size that has no room in `usize`, and by how many they were to be shifted.
#[derive(Debug)]
#[cfg_attr(verus_only, verus_verify)]
pub struct SizeOverflow {
    pub bits: usize,
    pub shift: u32,
}

/// Reads a size in the header of a delta from `start` on, and returns it with the position behind it.
///
/// C reads one byte past the end if there is no data left, which is a NUL in
/// Git's buffers; the position is past the end in this case.
#[cfg_attr(verus_only, verus_spec(ret =>
    requires
        start < usize::MAX - 11,
        delta.len() < usize::MAX,
    ensures
        match ret {
            Ok((size, pos)) => header_from(delta@, start as int, 0, 0) == Some((size, pos as int)) && pos <= start + 11,
            Err(_) => header_from(delta@, start as int, 0, 0) is None,
        },
))]
pub fn hdr_size(delta: &[u8], start: usize) -> Result<(usize, usize), SizeOverflow> {
    let mut pos = start;
    let mut size: usize = 0;
    let mut i: u32 = 0;
    #[cfg_attr(verus_only, verus_spec(
        invariant
            start < usize::MAX - 11,
            i < 71,
            7 * (pos - start) == i,
            header_from(delta@, start as int, 0, 0) == header_from(delta@, pos as int, size, i),
        decreases 71 - i,
    ))]
    loop {
        let cmd = if pos < delta.len() { delta[pos] as usize } else { 0 };
        pos += 1;
        let bits = cmd & 0x7f;
        if i >= 64 || (bits << i) >> i != bits {
            return Err(SizeOverflow { bits, shift: i });
        }
        size |= bits << i;
        i += 7;
        if cmd & 0x80 == 0 || pos >= delta.len() {
            return Ok((size, pos));
        }
    }
}

/// the smallest possible delta size is 4 bytes
#[cfg_attr(verus_only, verus_verify)]
pub const DELTA_SIZE_MIN: usize = 4;

/// Reads the header of a delta: where its instructions begin, and the size of the result. `None` if it is not one for `src`.
#[cfg_attr(verus_only, verus_spec(ret =>
    requires
        delta.len() <= isize::MAX,
    ensures
        ret is Ok && ret.unwrap() is Some <==> delta.len() >= DELTA_SIZE_MIN && has_header(src@, delta@),
        ret is Ok && ret.unwrap() is Some ==> ({
            let (pos, size) = ret.unwrap().unwrap();
            header_from(delta@, header_from(delta@, 0, 0, 0).unwrap().1, 0, 0) == Some((size, pos as int))
        }),
))]
pub fn begin(src: &[u8], delta: &[u8]) -> Result<Option<(usize, usize)>, SizeOverflow> {
    if delta.len() < DELTA_SIZE_MIN {
        return Ok(None);
    }

    // make sure the orig file size matches what we expect
    let (size, pos) = hdr_size(delta, 0)?;
    if size != src.len() {
        return Ok(None);
    }

    // now the result size
    let (size, pos) = hdr_size(delta, pos)?;
    Ok(Some((pos, size)))
}

/// Why a delta cannot be applied.
#[cfg_attr(verus_only, verus_verify)]
pub enum BadDelta {
    /// It takes more than there is, or gives another size.
    Wild,
    /// 0 is reserved for future encoding extensions. In the mean time we must
    /// fail when encountering it (might be data corruption).
    Opcode,
}

/// The byte at `*pos` if `cmd` says that it is there.
#[cfg_attr(verus_only, verus_spec(ret =>
    requires
        *old(pos) <= delta.len(),
    ensures
        ret is None <==> cmd & bit != 0 && *old(pos) == delta.len(),
        ret is Some ==> ret.unwrap() == param_at(delta@, cmd, bit, *old(pos) as int),
        ret is Some ==> *final(pos) == *old(pos) + if cmd & bit != 0 { 1int } else { 0 },
        *final(pos) <= delta.len(),
))]
fn cp_param(delta: &[u8], pos: &mut usize, cmd: u8, bit: u8) -> Option<usize> {
    if cmd & bit == 0 {
        return Some(0);
    }
    if *pos >= delta.len() {
        return None;
    }
    let byte = delta[*pos] as usize;
    *pos += 1;
    Some(byte)
}

/// The offset and the size of a copy, whose parameters begin at `*pos`.
#[cfg_attr(verus_only, verus_spec(ret =>
    requires
        *old(pos) <= delta.len(),
    ensures
        ret is Some <==> *old(pos) + params(cmd, 0x80) <= delta.len(),
        ret is Some ==> *final(pos) == *old(pos) + params(cmd, 0x80),
        ret is Some ==> ret.unwrap().0 == copy_offset(delta@, cmd, *old(pos) as int),
        ret is Some ==> ret.unwrap().1 == copy_size(delta@, cmd, *old(pos) as int),
))]
fn cp_params(delta: &[u8], pos: &mut usize, cmd: u8) -> Option<(usize, usize)> {
    let mut cp_off = cp_param(delta, pos, cmd, 0x01)?;
    cp_off |= cp_param(delta, pos, cmd, 0x02)? << 8usize;
    cp_off |= cp_param(delta, pos, cmd, 0x04)? << 16usize;
    cp_off |= cp_param(delta, pos, cmd, 0x08)? << 24usize;
    let mut cp_size = cp_param(delta, pos, cmd, 0x10)?;
    cp_size |= cp_param(delta, pos, cmd, 0x20)? << 8usize;
    cp_size |= cp_param(delta, pos, cmd, 0x40)? << 16usize;
    if cp_size == 0 {
        cp_size = 0x10000;
    }
    Some((cp_off, cp_size))
}

/// Runs the instructions from `start` on, and appends the `size` bytes that they give.
#[cfg_attr(verus_only, verus_spec(ret =>
    requires
        src.len() <= isize::MAX,
        delta.len() <= isize::MAX,
    ensures
        ret is Ok <==> gives(run(src@, delta@, start as int, delta.len() as int), size as int),
        ret is Ok ==> final(out)@ == old(out)@ + run(src@, delta@, start as int, delta.len() as int).unwrap(),
))]
pub fn apply(src: &[u8], delta: &[u8], start: usize, size: usize, out: &mut Vec<u8>) -> Result<(), BadDelta> {
    let mut pos = start;
    let mut left = size;
    #[cfg_attr(verus_only, verus_spec(
        invariant
            src.len() <= isize::MAX,
            delta.len() <= isize::MAX,
            pos <= delta.len() || pos == start,
            applying(src@, delta@, start as int, size as int, old(out)@, pos as int, left as int, out@),
        decreases delta.len() - pos,
    ))]
    while pos < delta.len() {
        let cmd = delta[pos];
        pos += 1;
        if cmd & 0x80 != 0 {
            let Some((cp_off, cp_size)) = cp_params(delta, &mut pos, cmd) else { return Err(BadDelta::Wild) };
            if cp_off + cp_size > src.len() || cp_size > left {
                return Err(BadDelta::Wild);
            }
            out.extend_from_slice(&src[cp_off..cp_off + cp_size]);
            left -= cp_size;
        } else if cmd != 0 {
            let cmd = cmd as usize;
            if cmd > left || cmd > delta.len() - pos {
                return Err(BadDelta::Wild);
            }
            out.extend_from_slice(&delta[pos..pos + cmd]);
            pos += cmd;
            left -= cmd;
        } else {
            return Err(BadDelta::Opcode);
        }
    }

    // sanity check
    if pos != delta.len() || left != 0 {
        return Err(BadDelta::Wild);
    }
    Ok(())
}
