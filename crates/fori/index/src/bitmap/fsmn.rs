//! FSMN contains a timestamp or a NUL-terminated token, then one sized bitmap.
#[cfg(verus_only)]
use super::expand;
use super::{decode, frame};
#[cfg(verus_only)]
use vstd::prelude::*;

#[cfg_attr(verus_only, verus_verify)]
pub(super) enum Failure {
    Invalid,
    Version,
}

#[cfg_attr(verus_only, verus_verify)]
pub(super) enum Token<'a> {
    Timestamp(&'a [u8]),
    Opaque(&'a [u8]),
}

#[cfg(verus_only)]
verus! {
    pub(super) open spec fn unsupported(s: Seq<u8>) -> bool {
        s.len() >= 4 && frame::be(s, 0) != 1 && frame::be(s, 0) != 2
    }

    pub(super) open spec fn first(bytes: Seq<u8>, n: int) -> bool {
        &&& 0 <= n < bytes.len()
        &&& bytes[n] == 0
        &&& forall|i: int| 0 <= i < n ==> #[trigger] bytes[i] != 0
    }

    pub(super) open spec fn boundary(s: Seq<u8>, at: int) -> bool {
        &&& 4 <= at <= s.len()
        &&& (frame::be(s, 0) == 1 && at == 12 ||
            frame::be(s, 0) == 2 && first(s.skip(4), at - 5))
    }

    pub(super) open spec fn token(s: Seq<u8>, at: int, t: Token) -> bool {
        match t {
            Token::Timestamp(b) => frame::be(s, 0) == 1 && b@ == s.subrange(4, 12),
            Token::Opaque(b) => frame::be(s, 0) == 2 && b@ == s.subrange(4, at - 1),
        }
    }

    pub(super) open spec fn complete(b: Seq<u8>, limit: usize) -> bool {
        decode::accepted(b, limit) && decode::end(b) + 4 == b.len()
    }

    pub(super) open spec fn valid(s: Seq<u8>, at: int, limit: usize) -> bool {
        &&& boundary(s, at)
        &&& at + 4 <= s.len()
        &&& frame::be(s, at) == s.len() - at - 4
        &&& complete(s.skip(at + 4), limit)
    }

    proof fn unique(s: Seq<u8>, a: int, b: int)
        requires boundary(s, a), boundary(s, b),
        ensures a == b,
    {
        if a < b { assert(s.skip(4)[a-5] != 0); }
        if b < a { assert(s.skip(4)[b-5] != 0); }
    }

    #[verifier::prophetic]
    pub(super) open spec fn search<F: Fn(&[u8]) -> Option<usize>>(find: F) -> bool {
        &&& forall|b: &[u8]| #[trigger] find.requires((b,))
        &&& forall|b: &[u8], n: Option<usize>| #[trigger] find.ensures((b,), n) ==> match n {
            Some(i) => first(b@, i as int),
            None => forall|i: int| 0 <= i < b.len() ==> #[trigger] b@[i] != 0,
        }
    }
}

#[cfg_attr(verus_only, verus_spec(ret =>
    requires search(find),
    ensures (ret is Err && ret->Err_0 is Version) <==> unsupported(input@),
        forall|at: int| #[trigger] boundary(input@, at) ==> ret is Ok &&
            (ret->Ok_0).1@ == input@.skip(at) && token(input@, at, (ret->Ok_0).0),
        ret is Ok ==> boundary(input@, input.len() - (ret->Ok_0).1.len()),
))]
#[inline]
fn header(input: &[u8], find: impl Fn(&[u8]) -> Option<usize>) -> Result<(Token<'_>, &[u8]), Failure> {
    let mut data = input;
    let version = frame::field(&mut data).ok_or(Failure::Invalid)?;
    match version {
        1 => {
            let (stamp, rest) = data.split_at_checked(8).ok_or(Failure::Invalid)?;
            #[cfg(verus_only)]
            proof! {
                assert(stamp@ =~= input@.subrange(4, 12));
                assert(rest@ =~= input@.skip(12));
            }
            Ok((Token::Timestamp(stamp), rest))
        }
        2 => {
            let n = find(data).ok_or(Failure::Invalid)?;
            let (opaque, tail) = data.split_at_checked(n).ok_or(Failure::Invalid)?;
            let (_, rest) = tail.split_at_checked(1).ok_or(Failure::Invalid)?;
            #[cfg(verus_only)]
            proof! {
                assert(boundary(input@, 5 + n));
                assert forall|at: int| #[trigger] boundary(input@, at) implies at == 5 + n by {
                    unique(input@, at, 5 + n);
                }
                assert(opaque@ =~= input@.subrange(4, 4+n));
                assert(rest@ =~= input@.skip(5+n));
            }
            Ok((Token::Opaque(opaque), rest))
        }
        _ => Err(Failure::Version),
    }
}

#[cfg_attr(verus_only, verus_spec(ret =>
    requires input.len() <= usize::MAX, search(find),
        forall|b: [u8; 4]| #[trigger] trailer.requires((b,)),
        forall|b: [u8; 4], n: u32| #[trigger] trailer.ensures((b,), n) ==> frame::be(b@, 0) == n,
        forall|s: &[u8]| s@.len() == 8 ==> #[trigger] read.requires((s,)), expand::exact(read),
    ensures (ret is Err && ret->Err_0 is Version) <==> unsupported(input@),
        (ret is Ok <==> exists|at: int| #[trigger] valid(input@, at, count)),
        forall|at: int| #[trigger] valid(input@, at, count) ==> ret is Ok &&
            token(input@, at, (ret->Ok_0).0) && ({
                let b = input@.skip(at+4);
                (ret->Ok_0).1@ == decode::unpack(b.subrange(8, decode::end(b)))
            }),
))]
#[inline]
pub(super) fn parse(
    input: &[u8],
    count: usize,
    find: impl Fn(&[u8]) -> Option<usize>,
    trailer: impl Fn([u8; 4]) -> u32,
    read: impl Fn(&[u8]) -> Option<u64>,
) -> Result<(Token<'_>, Vec<u64>), Failure> {
    let (token, mut data) = header(input, find)?;
    #[cfg(verus_only)]
    let at = input.len() - data.len();
    let size = frame::field(&mut data).ok_or(Failure::Invalid)?;
    #[cfg(verus_only)]
    proof! {
        let s = input@;
        assert(s.skip(at as int)[0] == s[at as int]);
        assert(s.skip(at as int)[1] == s[at+1]);
        assert(s.skip(at as int)[2] == s[at+2]);
        assert(s.skip(at as int)[3] == s[at+3]);
        assert(size == frame::be(s, at as int));
        assert(data@ =~= s.skip(at+4));
        assert forall|i: int| #[trigger] valid(s, i, count) implies i == at by {
            unique(s, i, at as int);
        }
    }
    if size != data.len() {
        return Err(Failure::Invalid);
    }
    let dirty = decode::bitmap(&mut data, count, trailer, read).ok_or(Failure::Invalid)?;
    #[cfg(verus_only)]
    proof! {
        let b = input@.skip(at+4);
        assert(decode::accepted(b, count));
        assert(dirty@ == decode::unpack(b.subrange(8, decode::end(b))));
    }
    if !data.is_empty() {
        return Err(Failure::Invalid);
    }
    #[cfg(verus_only)]
    proof! { assert(valid(input@, at as int, count)); }
    Ok((token, dirty))
}
