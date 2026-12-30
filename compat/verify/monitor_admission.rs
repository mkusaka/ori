//! F101: extension framing, selection, monitor decoding and ordinal validity.
use super::{Extension, decode, dispatch, envelope, expand, extension, frame, fsmn, sections,
    select, selected, slot};
use vstd::prelude::*;

verus! {

enum Outcome<'a> {
    Framing(sections::Failure),
    Metadata(extension::Failure),
    Absent,
    Monitor(fsmn::Failure),
    Ready(fsmn::Token<'a>, bool),
}

spec fn words(s: Seq<u8>, at: int) -> Seq<u64> {
    let bitmap = s.skip(at + 4);
    decode::unpack(bitmap.subrange(8, decode::end(bitmap)))
}

spec fn decoded(s: Seq<u8>, count: usize, pos: usize, result: Outcome) -> bool {
    match result {
        Outcome::Monitor(fsmn::Failure::Version) => fsmn::unsupported(s),
        Outcome::Monitor(fsmn::Failure::Invalid) => !fsmn::unsupported(s) &&
            forall|at: int| !#[trigger] fsmn::valid(s, at, count),
        Outcome::Ready(token, valid) => {
            &&& exists|at: int| #[trigger] fsmn::valid(s, at, count)
            &&& forall|at: int| #[trigger] fsmn::valid(s, at, count) ==>
                fsmn::token(s, at, token) && valid == !slot::present(words(s, at), pos)
        },
        _ => false,
    }
}

spec fn outcome(s: Seq<u8>, body: usize, width: usize, count: usize, pos: usize,
    unnamed: bool, sparse: bool, result: Outcome) -> bool {
    match sections::parse(s, body, Seq::empty()) {
        Err(e) => result == Outcome::Framing(e),
        Ok(_) => match selected(s, width, unnamed, sparse) {
            Err(e) => result == Outcome::Metadata(e),
            Ok(None) => result is Absent,
            Ok(Some(data)) => decoded(data, count, pos, result),
        },
    }
}

// A framing failure after a complete prefix wins even if the prefix contains
// unusable metadata. Neither earlier records nor their offsets change the error.
proof fn later(prefix: Seq<u8>, tail: Seq<u8>, body: usize, before: Seq<Extension>,
    after: Seq<Extension>, error: sections::Failure)
    requires prefix.len() + tail.len() <= body,
        sections::parse(prefix, body, before) is Ok,
        sections::parse(tail, body, Seq::empty()) == Err(error),
    ensures sections::parse(prefix + tail, body, after) == Err(error),
    decreases prefix.len(),
{
    reveal_with_fuel(sections::parse, 2);
    let s = prefix + tail;
    if prefix.len() == 0 {
        assert(s =~= tail);
        error_independent(tail, body, Seq::empty(), after, error);
        return;
    }
    assert(sections::tag(s) == sections::tag(prefix));
    assert(sections::length(s) == sections::length(prefix));
    let tag = sections::tag(prefix);
    let n = sections::length(prefix);
    let a = body - prefix.len() + 8;
    let b = body - s.len() + 8;
    let old_row = Extension { tag, payload: a as usize..(a+n) as usize };
    let new_row = Extension { tag, payload: b as usize..(b+n) as usize };
    let left = if dispatch::known(tag) { before.push(old_row) } else { before };
    let right = if dispatch::known(tag) { after.push(new_row) } else { after };
    assert(s.skip(8+n) =~= prefix.skip(8+n) + tail);
    later(prefix.skip(8+n), tail, body, left, right, error);
}

proof fn error_independent(s: Seq<u8>, body: usize, a: Seq<Extension>, b: Seq<Extension>, e: sections::Failure)
    requires sections::parse(s, body, a) == Err(e),
    ensures sections::parse(s, body, b) == Err(e),
    decreases s.len(),
{
    reveal_with_fuel(sections::parse, 2);
    if s.len() >= 8 && 8 + sections::length(s) <= s.len() {
        let tag = sections::tag(s);
        if dispatch::known(tag) || 65 <= s[0] <= 90 {
            let start = body - s.len() + 8;
            let row = Extension { tag, payload: start as usize..(start + sections::length(s)) as usize };
            error_independent(s.skip(8 + sections::length(s)), body,
                if dispatch::known(tag) { a.push(row) } else { a },
                if dispatch::known(tag) { b.push(row) } else { b }, e);
        }
    }
}

fn evaluate<'a>(data: &'a [u8], count: usize, pos: usize,
    find: impl Fn(&[u8]) -> Option<usize>, trailer: impl Fn([u8; 4]) -> u32,
    read: impl Fn(&[u8]) -> Option<u64>) -> (result: Outcome<'a>)
    requires fsmn::search(find),
        forall|a: [u8; 4]| #[trigger] trailer.requires((a,)),
        forall|a: [u8; 4], n: u32| #[trigger] trailer.ensures((a,), n) ==> frame::be(a@, 0) == n,
        forall|s: &[u8]| s@.len() == 8 ==> #[trigger] read.requires((s,)), expand::exact(read),
    ensures decoded(data@, count, pos, result),
{
    match fsmn::parse(data, count, find, trailer, read) {
        Err(e) => Outcome::Monitor(e),
        Ok((token, dirty)) => {
            let valid = !slot::set(&dirty, pos);
            assert forall|at: int| #[trigger] fsmn::valid(data@, at, count) implies
                valid == !slot::present(words(data@, at), pos) by {
                assert(dirty@ == words(data@, at));
            }
            Outcome::Ready(token, valid)
        },
    }
}

fn admit<'a>(image: &'a [u8], body: usize, rest: &[u8], width: usize, count: usize, pos: usize,
    unnamed: bool, sparse: bool, find: impl Fn(&[u8]) -> Option<usize>,
    trailer: impl Fn([u8; 4]) -> u32, read: impl Fn(&[u8]) -> Option<u64>) -> (result: Outcome<'a>)
    requires rest.len() <= body <= image.len(), rest@ == image@.subrange(body - rest.len(), body as int),
        fsmn::search(find),
        forall|a: [u8; 4]| #[trigger] trailer.requires((a,)),
        forall|a: [u8; 4], n: u32| #[trigger] trailer.ensures((a,), n) ==> frame::be(a@, 0) == n,
        forall|s: &[u8]| s@.len() == 8 ==> #[trigger] read.requires((s,)), expand::exact(read),
    ensures outcome(rest@, body, width, count, pos, unnamed, sparse, result),
{
    let rows = match envelope::finish(body, rest) {
        Err(e) => return Outcome::Framing(e),
        Ok((_, rows)) => rows,
    };
    match select(image, body, rest, &rows, width, unnamed, sparse) {
        Err(e) => Outcome::Metadata(e),
        Ok(None) => Outcome::Absent,
        Ok(Some(data)) => evaluate(data, count, pos, find, trailer, read),
    }
}

fn check(image: &[u8], width: usize, consumed: usize, unnamed: bool, sparse: bool, pos: usize,
    find: impl Fn(&[u8]) -> Option<usize>, trailer: impl Fn([u8; 4]) -> u32,
    read: impl Fn(&[u8]) -> Option<u64>)
    requires fsmn::search(find),
        forall|a: [u8; 4]| #[trigger] trailer.requires((a,)),
        forall|a: [u8; 4], n: u32| #[trigger] trailer.ensures((a,), n) ==> frame::be(a@, 0) == n,
        forall|s: &[u8]| s@.len() == 8 ==> #[trigger] read.requires((s,)), expand::exact(read),
{
    let Ok(e) = envelope::read(image, width) else { return };
    let Some((_, rest)) = e.rows.split_at_checked(consumed) else { return };
    let body = e.body.len();
    assert(rest@ =~= image@.subrange(body - rest.len(), body as int));
    let count = e.count;
    assert(count == envelope::be(image@, 8));
    let result = admit(image, body, rest, width, count, pos, unnamed, sparse, find, trailer, read);
    assert(outcome(rest@, body, width, e.count, pos, unnamed, sparse, result));
}
}
