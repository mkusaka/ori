//! F139–141: from the record cursor to the key and reference action.
use super::block::{self, Reference, field, length, less, number};
use vstd::prelude::*;

verus! {

// The first byte alone distinguishes a zero prefix on a successful read.
pub(super) proof fn consumed(s: Seq<u8>, acc: int)
    requires 0 <= acc <= u64::MAX,
    ensures number(s, acc).0 is Some ==> {
        let (v, rest) = number(s, acc);
        &&& rest.len() < s.len()
        &&& rest == s.skip(s.len()-rest.len())
        &&& (v == Some(0) <==> acc == 0 && s[0] == 0)
        &&& v == Some(0) ==> rest == s.skip(1)
    },
    decreases s.len(),
{
    reveal_with_fuel(number, 2);
    if s.len() > 0 && s[0] >= 128 && number(s, acc).0 is Some {
        let n = acc * 128 + s[0] as int % 128 + 1;
        consumed(s.skip(1), n);
        let rest = number(s, acc).1;
        assert(s.skip(1).skip(s.len()-1-rest.len()) =~= s.skip(s.len()-rest.len()));
    }
}

// A concrete witness for the native byte slice comparison used in next_key.
fn compare(a: &[u8], b: &[u8]) -> (r: bool)
    ensures r == less(a@, b@),
{
    let mut i = 0usize;
    assert(a@.take(0) =~= b@.take(0));
    while i < a.len() && i < b.len() && a[i] == b[i]
        invariant i <= a.len(), i <= b.len(), a@.take(i as int) == b@.take(i as int),
        decreases a.len() - i,
    {
        assert(a@.take(i+1) =~= b@.take(i+1));
        i += 1;
    }
    proof {
        if less(a@, b@) {
            let j = choose|j: int| 0 <= j <= a.len() && j < b.len() && #[trigger] a@.take(j) == b@.take(j) &&
                (j == a.len() || a@[j] < b@[j]);
            if j < i { assert(a@.take(i as int)[j] == b@.take(i as int)[j]); }
            if j > i { assert(a@.take(j)[i as int] == b@.take(j)[i as int]); }
            assert(i == j);
        }
    }
    i < b.len() && (i == a.len() || a[i] < b[i])
}

proof fn common(a: Seq<u8>, p: int, suffix: Seq<u8>)
    requires 0 <= p <= a.len(),
    ensures less(a.skip(p), suffix) == less(a, a.take(p) + suffix),
{
    let b = a.take(p) + suffix;
    if less(a.skip(p), suffix) {
        let j = choose|j: int| 0 <= j <= a.skip(p).len() && j < suffix.len() &&
            #[trigger] a.skip(p).take(j) == suffix.take(j) && (j == a.skip(p).len() || a.skip(p)[j] < suffix[j]);
        assert(a.take(p+j) =~= a.take(p) + a.skip(p).take(j));
        assert(b.take(p+j) =~= a.take(p) + suffix.take(j));
        assert(a.take(p+j) == b.take(p+j));
    }
    if less(a, b) {
        let i = choose|i: int| 0 <= i <= a.len() && i < b.len() && #[trigger] a.take(i) == b.take(i) &&
            (i == a.len() || a[i] < b[i]);
        assert(i >= p);
        assert(a.skip(p).take(i-p) =~= a.take(i).skip(p));
        assert(suffix.take(i-p) =~= b.take(i).skip(p));
        assert(a.skip(p).take(i-p) == suffix.take(i-p));
    }
}

pub(super) open spec fn header(s: Seq<u8>, key: Seq<u8>) -> (Option<(Seq<u8>, usize)>, Seq<u8>) {
    let (prefix, rest) = length(s);
    if prefix is None { (None, rest) } else {
        let (f, tail) = field(rest);
        if f is None { (None, tail) } else {
            let p = prefix->Some_0 as int;
            let (suffix, tag) = f->Some_0;
            let next = key.take(p) + suffix;
            if p <= key.len() && next.len() <= 65536 && less(key, next) {
                (Some((next, tag)), tail)
            } else { (None, tail) }
        }
    }
}

fn key_step(data: &mut &[u8], key: &mut Vec<u8>) -> (tag: Option<(usize, usize)>)
    ensures ({
        let (h, tail) = header((*old(data))@, old(key)@);
        &&& (*final(data))@ == tail
        &&& match h {
            None => tag is None && final(key)@ == old(key)@,
            Some((next, t)) => tag is Some && tag->Some_0.1 == t && final(key)@ == next &&
                less(old(key)@, next) && length((*old(data))@).0 == Some(tag->Some_0.0),
        }
    }),
{
    let prefix = block::len(data)?;
    proof {
        consumed((*old(data))@, 0);
        assert(prefix == 0 <==> (*old(data))@[0] == 0);
    }
    let (suffix, tag) = block::suffix(data)?;
    proof { if prefix <= key.len() { common(key@, prefix as int, suffix@); } }
    if block::ordered(key, prefix, suffix, compare).is_err() { return None; }
    if prefix == 0 { assert(key@ =~= suffix@); }
    Some((prefix, tag))
}

// For a stored name, determine the reference action before reading a target.
pub(super) fn check(data: &mut &[u8], key: &mut Vec<u8>, min: u64, max: u64)
    -> (r: Option<(usize, u64, Reference)>)
    ensures ({
        let (h, rest) = header((*old(data))@, old(key)@);
        let (delta, tail) = number(rest, 0);
        &&& (*final(data))@ == if h is Some { tail } else { rest }
        &&& (r is Some <==> h is Some && h->Some_0.1 <= 3 && delta is Some && min + delta->Some_0 <= max)
        &&& r is Some ==> {
            &&& length((*old(data))@).0 == Some(r->Some_0.0)
            &&& r->Some_0.1 == min + delta->Some_0
            &&& (r->Some_0.2 is Delete <==> h->Some_0.1 == 0)
            &&& (r->Some_0.2 is Direct <==> h->Some_0.1 == 1)
            &&& (r->Some_0.2 is Peeled <==> h->Some_0.1 == 2)
            &&& (r->Some_0.2 is Symbolic <==> h->Some_0.1 == 3)
            &&& final(key)@ == h->Some_0.0 && less(old(key)@, final(key)@)
        }
    }),
{
    let (prefix, tag) = key_step(data, key)?;
    let delta = block::var(data)?;
    let index = block::update(min, max, delta)?;
    Some((prefix, index, block::reference(tag)?))
}
}
