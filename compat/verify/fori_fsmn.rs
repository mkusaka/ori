//! F62: FSMN token and dirty bitmap boundaries.
#![feature(proc_macro_hygiene)]
#[path = "../../crates/fori/index/src/bitmap/marker.rs"]
mod marker;
#[path = "../../crates/fori/index/src/bitmap/frame.rs"]
mod frame;
#[path = "../../crates/fori/index/src/bitmap/expand.rs"]
mod expand;
#[path = "../../crates/fori/index/src/bitmap/decode.rs"]
mod decode;
#[path = "../../crates/fori/index/src/bitmap/fsmn.rs"]
mod fsmn;
use vstd::prelude::*;
verus! {
// Both token formats must hand the same bytes and entry budget to the decoder.
proof fn payload(header: Seq<u8>, size: Seq<u8>, body: Seq<u8>, limit: usize)
    requires fsmn::boundary(header, header.len() as int), size.len() == 4,
    ensures ({
        let s = header + size + body;
        let at = header.len() as int;
        &&& fsmn::boundary(s, at)
        &&& (fsmn::valid(s, at, limit) <==>
            frame::be(size, 0) == body.len() && fsmn::complete(body, limit))
        &&& s.skip(at + 4) == body
    }),
{
    let s = header + size + body;
    let at = header.len() as int;
    assert(frame::be(s, 0) == frame::be(header, 0));
    if frame::be(header, 0) == 2 {
        assert(s.skip(4)[at-5] == header.skip(4)[at-5]);
        assert forall|i: int| 0 <= i < at-5 implies #[trigger] s.skip(4)[i] != 0 by {
            assert(s.skip(4)[i] == header.skip(4)[i]);
        }
    }
    assert(frame::be(s, at) == frame::be(size, 0));
    assert(s.skip(at+4) =~= body);
}

proof fn versions(timestamp: Seq<u8>, token: Seq<u8>, size: Seq<u8>, body: Seq<u8>, limit: usize)
    requires timestamp.len() == 8, size.len() == 4,
        forall|i: int| 0 <= i < token.len() ==> #[trigger] token[i] != 0,
    ensures ({
        let a = seq![0u8, 0, 0, 1] + timestamp + size + body;
        let b = seq![0u8, 0, 0, 2] + token + seq![0u8] + size + body;
        &&& (fsmn::valid(a, 12, limit) <==> fsmn::valid(b, 5 + token.len() as int, limit))
        &&& (fsmn::valid(a, 12, limit) <==> frame::be(size, 0) == body.len() &&
            decode::accepted(body, limit) && decode::end(body) + 4 == body.len())
        &&& a.subrange(4, 12) == timestamp
        &&& b.subrange(4, 4 + token.len() as int) == token
        &&& a.skip(16) == b.skip(9 + token.len() as int)
    }),
{
    let a = seq![0u8, 0, 0, 1] + timestamp;
    let b = seq![0u8, 0, 0, 2] + token + seq![0u8];
    assert(b.skip(4) =~= token + seq![0u8]);
    assert forall|i: int| 0 <= i < token.len() implies #[trigger] b.skip(4)[i] != 0 by {
        assert(b.skip(4)[i] == token[i]);
    }
    payload(a, size, body, limit);
    payload(b, size, body, limit);
    assert((a + size + body).subrange(4, 12) =~= timestamp);
    assert((b + size + body).subrange(4, 4 + token.len() as int) =~= token);
}

// A valid first frame must not mask any extra bytes, even if the outer size
// was adjusted to cover them.
proof fn trailing(body: Seq<u8>, extra: Seq<u8>, limit: usize)
    requires fsmn::complete(body, limit), extra.len() > 0,
    ensures !fsmn::complete(body + extra, limit),
{
    assert(frame::be(body + extra, 4) == frame::be(body, 4));
}
}
