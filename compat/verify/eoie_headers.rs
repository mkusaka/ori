//! Witness the header bytes passed to the EOIE digest callback.
use super::eoie;
use vstd::prelude::*;

verus! {
pub(super) open spec fn headers(s: Seq<u8>) -> Seq<u8>
    decreases s.len(),
{
    if s.len() < 8 || eoie::span(s) > s.len() { Seq::empty() }
    else { s.take(8) + headers(s.skip(eoie::span(s))) }
}

proof fn exact<F: Fn(Vec<u8>, &[u8]) -> Vec<u8>>(s: Seq<u8>, state: Vec<u8>, step: F, result: Vec<u8>)
    requires eoie::fold(s, state, step, result),
        forall|v: Vec<u8>, h: &[u8], n: Vec<u8>| #[trigger] step.ensures((v, h), n) ==> n@ == v@ + h@,
    ensures result@ == state@ + headers(s),
    decreases s.len(),
{
    reveal_with_fuel(eoie::fold, 2);
    if s.len() > 0 {
        let (h, next) = choose|h: &[u8], next: Vec<u8>| h@ == s.take(8) && #[trigger] step.ensures((state, h), next)
            && eoie::fold(s.skip(eoie::span(s)), next, step, result);
        exact(s.skip(eoie::span(s)), next, step, result);
    }
    assert(result@ =~= state@ + headers(s));
}

fn append(v: Vec<u8>, h: &[u8]) -> (n: Vec<u8>)
    ensures n@ == v@ + h@,
{
    let mut out = v;
    out.extend_from_slice(h);
    out
}

pub(super) fn stream(input: &[u8]) -> (r: Option<Vec<u8>>)
    ensures r is Some <==> eoie::complete(input@),
        r is Some ==> r->Some_0@ == headers(input@),
{
    let step = append;
    let initial = Vec::new();
    let scanned = eoie::scan(input, initial, step);
    if let Some(result) = &scanned {
        proof {
            exact(input@, initial, step, *result);
            assert(result@ =~= headers(input@));
        }
    }
    scanned
}
}
