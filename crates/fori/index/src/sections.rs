//! Decode the extension suffix without including the index checksum.
use super::{dispatch, dispatch::Extension, extension};
#[cfg(verus_only)]
use vstd::prelude::*;

#[cfg_attr(verus_only, verus_verify)]
pub(super) enum Failure {
    Truncated,
    Mandatory,
}

#[cfg(verus_only)]
verus! {
    pub(super) open spec fn tag(s: Seq<u8>) -> [u8; 4] {
        [s[0], s[1], s[2], s[3]]
    }

    pub(super) open spec fn length(s: Seq<u8>) -> int {
        s[4] * 0x1000000 + s[5] * 0x10000 + s[6] * 0x100 + s[7]
    }

    pub(super) open spec fn parse(s: Seq<u8>, body: usize, rows: Seq<Extension>) -> Result<Seq<Extension>, Failure>
        decreases s.len(),
    {
        if s.len() == 0 {
            Ok(rows)
        } else if s.len() < 8 || 8 + length(s) > s.len() {
            Err(Failure::Truncated)
        } else if !dispatch::known(tag(s)) && !(65 <= s[0] <= 90) {
            Err(Failure::Mandatory)
        } else {
            let start = body - s.len() + 8;
            let row = Extension { tag: tag(s), payload: start as usize..(start + length(s)) as usize };
            parse(s.skip(8 + length(s)), body, if dispatch::known(tag(s)) { rows.push(row) } else { rows })
        }
    }

    pub(super) open spec fn bounded(rows: Seq<Extension>, base: int, end: int) -> bool {
        forall|i: int| 0 <= i < rows.len() ==> {
            let row = #[trigger] rows[i];
            &&& dispatch::known(row.tag)
            &&& base + 8 <= row.payload.start <= row.payload.end <= end
            &&& i > 0 ==> rows[i - 1].payload.end + 8 <= row.payload.start
        }
    }
}

#[cfg_attr(verus_only, verus_spec(ret =>
    requires input@.len() <= body,
    ensures match ret {
        Ok(rows) => parse(input@, body, Seq::empty()) == Ok(rows@) &&
            bounded(rows@, body - input@.len(), body as int) && 8 * rows@.len() <= input@.len(),
        Err(e) => parse(input@, body, Seq::empty()) == Err(e),
    },
))]
#[inline]
pub(super) fn read(input: &[u8], body: usize) -> Result<Vec<Extension>, Failure> {
    let mut rows = Vec::new();
    let mut data = input;
    #[cfg_attr(verus_only, verus_spec(
        invariant
            data@.len() <= input@.len() <= body,
            parse(input@, body, Seq::empty()) == parse(data@, body, rows@),
            bounded(rows@, body - input@.len(), body - data@.len()),
            8 * rows@.len() <= input@.len() - data@.len(),
        decreases data@.len(),
    ))]
    while !data.is_empty() {
        let (header, mut rest) = data.split_at_checked(8).ok_or(Failure::Truncated)?;
        let tag = [header[0], header[1], header[2], header[3]];
        let len = (header[4] as u32) * 0x1000000
            + (header[5] as u32) * 0x10000
            + (header[6] as u32) * 0x100
            + header[7] as u32;
        let payload = extension::payload(&mut rest, body, len as usize).ok_or(Failure::Truncated)?;
        #[cfg(verus_only)]
        proof! {
            assert(tag == self::tag(data@));
            assert(rest@ =~= data@.skip(8 + length(data@)));
        }
        if !dispatch::record(&mut rows, tag, payload) {
            return Err(Failure::Mandatory);
        }
        data = rest;
    }
    Ok(rows)
}
