//! Read the patched split expansion with an arbitrary checksum trailer.
use super::{envelope, stat_words};
use vstd::prelude::*;
verus! {
pub(super) fn recover_body<'a>(buffer: &'a mut Vec<u8>, trailer: &[u8], v: u32, count: usize) -> (r: envelope::Envelope<'a>)
    requires old(buffer)@.len() >= 12, old(buffer)@.take(4) == seq![b'D', b'I', b'R', b'C'],
        2 <= v <= 4, stat_words::be(old(buffer)@, 4) == v, stat_words::be(old(buffer)@, 8) == count,
    ensures r.body@ == old(buffer)@, r.rows@ == old(buffer)@.skip(12), r.version == v, r.count == count,
        r.trailer@ == trailer@, final(buffer)@ == r.body@ + trailer@,
{
    let ghost original = buffer@;
    buffer.extend_from_slice(trailer);
    let body = buffer.as_slice();
    proof {
        assert(body@.take(original.len() as int) =~= original);
        assert(body@.skip(original.len() as int) =~= trailer@);
        assert(original.take(4)[0] == b'D' && original.take(4)[1] == b'I');
        assert(original.take(4)[2] == b'R' && original.take(4)[3] == b'C');
        assert(envelope::be(body@, 4) == v);
        assert(envelope::be(body@, 8) == count);
    }
    let result = envelope::read(body, trailer.len());
    assert(result is Ok);
    let decoded = result.ok().unwrap();
    assert(decoded.version == v && decoded.count == count);
    assert(decoded.body@ == original && decoded.trailer@ == trailer@);
    assert(decoded.rows@ =~= original.skip(12));
    decoded
}
}
