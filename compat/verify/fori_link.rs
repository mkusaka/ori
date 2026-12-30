//! F30: split index base selection and bitmap handoff.
#![feature(proc_macro_hygiene)]
#[path = "../../crates/fori/index/src/split/link.rs"]
mod link;
#[path = "../../crates/fori/index/src/extension.rs"]
mod extension;
use vstd::prelude::*;

verus! {
fn binding(data: &[u8], base: &[u8], width: usize, equal: bool, nested: bool)
    requires width == 20 || width == 32, base@.len() == width,
        equal == (data@.take(width as int) == base@),
{
    let admitted = extension::admit(true, false, Some(data), None, width);
    let Some((id, maps)) = link::parts(data, width) else {
        assert(admitted == Err(extension::Failure::Invalid));
        return
    };
    assert(admitted == Ok(false));
    let allowed = link::accepts(equal, || -> (yes: bool)
        requires equal,
        ensures yes == nested,
    { nested });
    assert(allowed == (id@ == base@ && !nested));
    assert(allowed ==> base@ + maps@ =~= data@);
}

// Give each read a distinct result and suffix. The bitmap decoder itself
// is outside this proof; only the handoff between its calls is under test.
fn order(input: &[u8], first: usize, second: usize, fail: u8)
    requires 0 < first < second <= input@.len(),
{
    let n = input.len();
    let (_, middle) = input.split_at(first);
    let (_, tail) = input.split_at(second);
    let result = link::maps(input, |s: &[u8]| -> (r: Result<(Vec<u64>, &[u8]), u8>)
        ensures
            s@.len() == n ==> if fail == 1 { r == Err(1u8) } else {
                r is Ok && (r->Ok_0).0@ == seq![1u64] && (r->Ok_0).1@ == middle@
            },
            s@.len() != n ==> if fail == 2 { r == Err(2u8) } else {
                r is Ok && (r->Ok_0).0@ == seq![2u64] && (r->Ok_0).1@ == tail@
            },
    {
        let mut words = Vec::new();
        if s.len() == n {
            if fail == 1 { return Err(1u8); }
            words.push(1u64);
            Ok((words, middle))
        } else {
            if fail == 2 { return Err(2u8); }
            words.push(2u64);
            Ok((words, tail))
        }
    });
    proof {
        if fail == 1 || fail == 2 {
            assert(result == Err(fail));
        } else if second < n {
            assert(result == Ok(None));
        } else {
            assert(result is Ok && result->Ok_0 is Some);
            assert(((result->Ok_0)->Some_0).0@ == seq![1u64]);
            assert(((result->Ok_0)->Some_0).1@ == seq![2u64]);
        }
    }
}
}
