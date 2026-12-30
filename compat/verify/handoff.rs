//! F80: feed the successful field scan's actual cursor to the extension reader.
use super::{dispatch, envelope, sections, v4_fields};
use vstd::prelude::*;
verus! {
spec fn budget(body: int) -> int {
    if body * 8 < u32::MAX { body * 8 } else { u32::MAX as int }
}

spec fn scanned(input: &[u8], width: u8, version: u32, count: usize, rest: &[u8]) -> bool {
    if version == 4 {
        v4_fields::complete(input, width, count, budget(12int + input@.len()) as usize, rest)
    } else {
        super::complete(input, width, count, rest)
    }
}

fn scan<'a>(e: &envelope::Envelope<'a>, width: u8, j: usize) -> (ret: Option<&'a [u8]>)
    requires 12 + e.rows@.len() == e.body@.len() <= u32::MAX, 2 <= e.version <= 4,
    ensures e.count == 0 ==> ret == Some(e.rows),
        ret is Some ==> scanned(e.rows, width, e.version, e.count, ret->Some_0) &&
            ret->Some_0@.len() <= e.rows@.len() &&
            ret->Some_0@ == e.rows@.skip(e.rows@.len() - ret->Some_0@.len()),
{
    if e.version == 4 {
        let limit = e.body.len().saturating_mul(8).min(u32::MAX as usize);
        assert(limit == budget(e.body@.len() as int));
        v4_fields::check(e.rows, width, e.count, limit)
    } else {
        super::check(e.rows, width, e.count, j)
    }
}

// The scan witness and the extension parser must agree on a single absolute cut.
spec fn cut(image: Seq<u8>, width: u8, input: &[u8], rest: &[u8], end: usize) -> bool {
    let body = image.len() - width;
    &&& 12 <= end <= body
    &&& input@ == image.subrange(12, body)
    &&& rest@ == image.subrange(end as int, body)
    &&& scanned(input, width, envelope::be(image, 4) as u32, envelope::be(image, 8) as usize, rest)
    &&& image == image.take(12) + image.subrange(12, end as int) + rest@ + image.skip(body)
}

fn image(bytes: &[u8], width: u8, j: usize) {
    let Ok(e) = envelope::read(bytes, width as usize) else { return };
    let body = e.body.len();
    if body > u32::MAX as usize { return; }
    let Some(rest) = scan(&e, width, j) else {
        assert(envelope::be(bytes@, 8) > 0);
        return;
    };
    let base = body - rest.len();
    proof {
        assert(rest@ =~= bytes@.subrange(base as int, body as int));
        assert(bytes@ =~= bytes@.take(12) + bytes@.subrange(12, base as int) + rest@ + e.trailer@);
        assert(cut(bytes@, width, e.rows, rest, base));
        assert(e.count == 0 ==> base == 12);
    }
    let (end, extensions) = match envelope::finish(body, rest) {
        Err(error) => {
            assert(sections::parse(bytes@.subrange(base as int, body as int), body, Seq::empty()) == Err(error));
            return;
        },
        Ok(pair) => pair,
    };
    proof {
        assert(cut(bytes@, width, e.rows, rest, end));
        assert(sections::parse(bytes@.subrange(end as int, body as int), body, Seq::empty()) == Ok(extensions@));
        assert(sections::bounded(extensions@, end as int, bytes@.len() - width));
    }
}

// An empty row set must start parsing at byte 12, even if the first tag looks like row data.
fn empty(bytes: &[u8], width: u8, key: &[u8; 4])
    requires 12 + width <= bytes@.len() <= u32::MAX,
        bytes@[0] == b'D', bytes@[1] == b'I', bytes@[2] == b'R', bytes@[3] == b'C',
        2 <= envelope::be(bytes@, 4) <= 4, envelope::be(bytes@, 8) == 0,
{
    let e = envelope::read(bytes, width as usize).ok().unwrap();
    let body = e.body.len();
    let rest = scan(&e, width, 0).unwrap();
    let result = envelope::finish(body, rest);
    proof {
        assert(rest@ == bytes@.subrange(12, bytes@.len() - width));
        assert(result is Ok <==> sections::parse(rest@, body, Seq::empty()) is Ok);
    }
    if let Ok((end, extensions)) = result {
        assert(end == 12);
        if let Some(found) = dispatch::first(&extensions, key) {
            assert(20 <= found.payload.start <= found.payload.end <= bytes@.len() - width);
        }
    }
}
}
