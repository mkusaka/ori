//! F116: decode one deferred monitor against the expanded table, not the delta.
use super::{Flags, decode, expand, flags, fsmn, merged_reader, slot, storage::Span};
use vstd::prelude::*;
verus! {

// Checked bytewise witness for the native eight-byte reader.
fn long(s: &[u8]) -> (r: Option<u64>)
    requires s.len() == 8,
    ensures r == Some(expand::value(s@)),
{
    let hi = merged_reader::word([s[0], s[1], s[2], s[3]]);
    let lo = merged_reader::word([s[4], s[5], s[6], s[7]]);
    Some(hi as u64 * 0x100000000 + lo as u64)
}

spec fn words(s: Seq<u8>, at: int) -> Seq<u64> {
    let b = s.skip(at + 4);
    decode::unpack(b.subrange(8, decode::end(b)))
}

pub(super) open spec fn projected(span: Span, f: Flags, valid: bool) -> bool {
    &&& f.assume_valid == (span.bits & 0x8000 != 0)
    &&& f.skip_worktree == (span.extra & 0x4000 != 0)
    &&& f.intent_to_add == (span.extra & 0x2000 != 0)
    &&& f.fsmonitor_valid == valid
}

spec fn matches_map(spans: Seq<Span>, rows: Seq<Flags>, dirty: Option<Seq<u64>>) -> bool {
    &&& rows.len() == spans.len()
    &&& forall|i: int| 0 <= i < spans.len() ==> projected(spans[i], #[trigger] rows[i],
        dirty is Some && !slot::present(dirty->Some_0, i as usize))
}

fn apply(spans: &[Span], dirty: Option<&[u64]>) -> (rows: Vec<Flags>)
    ensures matches_map(spans@, rows@, match dirty { Some(w) => Some(w@), None => None }),
{
    let mut rows = Vec::new();
    let mut i = 0usize;
    while i < spans.len()
        invariant i == rows.len() <= spans.len(),
            forall|j: int| 0 <= j < i ==> projected(spans@[j], #[trigger] rows@[j],
                dirty is Some && !slot::present(dirty->Some_0@, j as usize)),
        decreases spans.len() - i,
    {
        let valid = match dirty {
            Some(w) => !slot::set(w, i),
            None => false,
        };
        let span = spans[i];
        let f = flags::decode(span.bits, span.extra, valid);
        assert(projected(span, f, valid));
        rows.push(f);
        i += 1;
    }
    rows
}

pub(super) type Read<'a> = Result<(Option<fsmn::Token<'a>>, Vec<Flags>), fsmn::Failure>;

pub(super) closed spec fn outcome(data: Option<Seq<u8>>, count: usize, spans: Seq<Span>, r: Read) -> bool {
    match data {
        None => r matches Ok((None, rows)) && matches_map(spans, rows@, None),
        Some(s) => match r {
            Err(fsmn::Failure::Version) => fsmn::unsupported(s),
            Err(fsmn::Failure::Invalid) => !fsmn::unsupported(s) &&
                forall|at: int| !#[trigger] fsmn::valid(s, at, count),
            Ok((Some(token), rows)) => {
                &&& exists|at: int| #[trigger] fsmn::valid(s, at, count)
                &&& forall|at: int| #[trigger] fsmn::valid(s, at, count) ==>
                    fsmn::token(s, at, token) && matches_map(spans, rows@, Some(words(s, at)))
            },
            _ => false,
        },
    }
}

pub(super) fn read<'a>(data: Option<&'a [u8]>, count: usize, spans: &[Span]) -> (r: Read<'a>)
    requires spans.len() == count,
    ensures outcome(super::metadata::view(data), count, spans@, r),
        r matches Ok((_, rows)) ==> rows.len() == count &&
            forall|i: int| 0 <= i < count ==> projected(spans@[i], #[trigger] rows@[i], rows@[i].fsmonitor_valid),
{
    let Some(s) = data else { return Ok((None, apply(spans, None))); };
    let (token, dirty) = fsmn::parse(s, count, merged_reader::zero, merged_reader::word, long)?;
    let rows = apply(spans, Some(dirty.as_slice()));
    assert forall|at: int| #[trigger] fsmn::valid(s@, at, count) implies
        matches_map(spans@, rows@, Some(words(s@, at))) by {
        assert(dirty@ == words(s@, at));
    }
    Ok((Some(token), rows))
}
}
