//! Locate index rows and extensions inside the checksummed body.
use super::{dispatch::Extension, sections};
#[cfg(verus_only)]
use vstd::prelude::*;

#[cfg_attr(verus_only, verus_verify)]
pub(super) enum Failure {
    Invalid,
    Version,
}

#[cfg_attr(verus_only, verus_verify)]
pub(super) struct Envelope<'a> {
    pub body: &'a [u8],
    pub trailer: &'a [u8],
    pub rows: &'a [u8],
    pub version: u32,
    pub count: usize,
}

#[cfg(verus_only)]
verus! {
    pub(super) open spec fn be(s: Seq<u8>, i: int) -> int {
        s[i] * 0x1000000 + s[i+1] * 0x10000 + s[i+2] * 256 + s[i+3]
    }

    pub(super) open spec fn parsed(s: Seq<u8>, width: usize, result: Result<Envelope, Failure>) -> bool {
        let end = s.len() - width;
        if end < 8 || s[0] != b'D' || s[1] != b'I' || s[2] != b'R' || s[3] != b'C' {
            result == Err(Failure::Invalid)
        } else if !(2 <= be(s, 4) <= 4) {
            result == Err(Failure::Version)
        } else if end < 12 {
            result == Err(Failure::Invalid)
        } else {
            let e = result->Ok_0;
            &&& result is Ok
            &&& e.body@ == s.take(end)
            &&& e.trailer@ == s.skip(end)
            &&& e.rows@ == s.subrange(12, end)
            &&& e.version == be(s, 4)
            &&& e.count == be(s, 8)
        }
    }
}

#[cfg_attr(verus_only, verus_spec(ret =>
    requires at + 4 <= s@.len() <= usize::MAX,
    ensures ret == be(s@, at as int),
))]
#[inline(always)]
fn word(s: &[u8], at: usize) -> u32 {
    (s[at] as u32) * 0x1000000 + (s[at + 1] as u32) * 0x10000 + (s[at + 2] as u32) * 256 + s[at + 3] as u32
}

#[cfg_attr(verus_only, verus_spec(ret =>
    ensures parsed(bytes@, width, ret),
))]
#[inline(always)]
pub(super) fn read(bytes: &[u8], width: usize) -> Result<Envelope<'_>, Failure> {
    let end = bytes.len().checked_sub(width).ok_or(Failure::Invalid)?;
    let (body, trailer) = bytes.split_at_checked(end).ok_or(Failure::Invalid)?;
    // DIRC followed by a complete version word.
    if end < 8 || word(body, 0) != 0x4449_5243 {
        return Err(Failure::Invalid);
    }
    // Preserve the version diagnostic even when the following count is truncated.
    let version = word(body, 4);
    if !(2..=4).contains(&version) {
        return Err(Failure::Version);
    }
    let (_, rows) = body.split_at_checked(12).ok_or(Failure::Invalid)?;
    let count = word(body, 8) as usize;
    #[cfg(verus_only)]
    proof! { assert(rows@ =~= bytes@.subrange(12, end as int)); }
    Ok(Envelope { body, trailer, rows, version, count })
}

#[cfg_attr(verus_only, verus_spec(ret =>
    requires rest@.len() <= body,
    ensures match ret {
        Ok((end, rows)) => {
            &&& end == body - rest@.len()
            &&& sections::parse(rest@, body, Seq::empty()) == Ok(rows@)
            &&& sections::bounded(rows@, end as int, body as int)
        },
        Err(e) => sections::parse(rest@, body, Seq::empty()) == Err(e),
    },
))]
#[inline(always)]
pub(super) fn finish(body: usize, rest: &[u8]) -> Result<(usize, Vec<Extension>), sections::Failure> {
    let end = body - rest.len();
    let extensions = sections::read(rest, body)?;
    Ok((end, extensions))
}
