//! F51: EOIE header stream and relative entry boundary.
#![feature(proc_macro_hygiene)]
#[path = "../../crates/fori/index/src/offsets/eoie.rs"]
mod eoie;
#[path = "../../crates/fori/index/src/stat.rs"]
mod stat;
#[path = "../../crates/fori/index/src/stat_words.rs"]
mod stat_words;
use vstd::prelude::*;

verus! {
spec fn headers(s: Seq<u8>) -> Seq<u8>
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

fn stream(input: &[u8]) {
    let step = append;
    let initial = Vec::new();
    if let Some(result) = eoie::scan(input, initial, step) {
        proof {
            exact(input@, initial, step, result);
            assert(result@ =~= headers(input@));
        }
    }
}
}
