//! From adjacent OID checks to a strict comparison cut for an arbitrary key.
use super::{row, search};
use super::graph_lookup::{compare, lex, sorted};
use std::cmp::Ordering;
use vstd::prelude::*;

verus! {
pub(super) open spec fn prior(ids: Seq<u8>, w: int, i: int, prev: Option<&[u8]>) -> bool {
    if i == 0 { prev is None } else { prev is Some && prev->Some_0@ == row(ids,w,i-1) && prev->Some_0@.len() == w }
}

spec fn increasing(ids: Seq<u8>, w: int, i: int) -> bool {
    &&& row(ids,w,i).len() == w
    &&& i > 0 ==> lex(row(ids,w,i-1),row(ids,w,i),0) == Ordering::Less
}

pub(super) closed spec fn adjacent(ids: Seq<u8>, w: int, n: int) -> bool {
    forall|i: int| 0 <= i < n ==> #[trigger] increasing(ids,w,i)
}

pub(super) proof fn empty(ids: Seq<u8>, w: int)
    ensures adjacent(ids,w,0),
{}

pub(super) fn accept(ids: &[u8], w: usize, i: usize, prev: Option<&[u8]>, id: &[u8], b: usize) -> (ok: bool)
    requires prior(ids@,w as int,i as int,prev), adjacent(ids@,w as int,i as int),
        id@ == row(ids@,w as int,i as int), id@.len() == w,
    ensures ok ==> id@.len() > 0 && id@[0] == b && adjacent(ids@,w as int,i+1),
        id@.len() > 0 && id@[0] == b && (i == 0 || lex(row(ids@,w as int,i-1),id@,0) == Ordering::Less) ==> ok,
{
    let ok = search::accept(prev,id,b,compare);
    if ok { assert(increasing(ids@,w as int,i as int)); }
    ok
}

// If the earlier row is already at least the key, a strictly later row
// is greater. Equal prefixes can be arbitrarily long.
proof fn after(x: Seq<u8>, y: Seq<u8>, key: Seq<u8>, j: int)
    requires x.len() == y.len() == key.len(), 0 <= j <= x.len(),
        lex(x,y,j) == Ordering::Less, lex(x,key,j) != Ordering::Less,
    ensures lex(y,key,j) == Ordering::Greater,
    decreases x.len()-j,
{
    reveal_with_fuel(lex, 2);
    if j < x.len() && x[j] == y[j] && x[j] == key[j] { after(x,y,key,j+1); }
}

proof fn later(ids: Seq<u8>, w: int, key: Seq<u8>, n: int, i: int, j: int)
    requires adjacent(ids,w,n), key.len() == w, 0 <= i < j < n,
        lex(row(ids,w,i),key,0) != Ordering::Less,
    ensures lex(row(ids,w,j),key,0) == Ordering::Greater,
    decreases j-i,
{
    if i+1 < j { later(ids,w,key,n,i,j-1); }
    assert(increasing(ids,w,j-1));
    assert(increasing(ids,w,j));
    after(row(ids,w,j-1),row(ids,w,j),key,0);
}

pub(super) proof fn partition(ids: Seq<u8>, w: int, key: Seq<u8>, a: int, b: int, n: int)
    -> (cut: (int,bool))
    requires adjacent(ids,w,n), key.len() == w, 0 <= a <= b <= n,
    ensures sorted(ids,w,|s: Seq<u8>| lex(s,key,0),a,b,cut.0,cut.1),
    decreases b-a,
{
    if a == b { (b,false) }
    else if lex(row(ids,w,a),key,0) == Ordering::Less {
        partition(ids,w,key,a+1,b,n)
    } else {
        assert forall|i: int| a < i < b implies lex(#[trigger] row(ids,w,i),key,0) == Ordering::Greater by {
            later(ids,w,key,n,a,i);
        }
        (a, lex(row(ids,w,a),key,0) == Ordering::Equal)
    }
}

proof fn reflexive(s: Seq<u8>, j: int)
    requires 0 <= j <= s.len(),
    ensures lex(s,s,j) == Ordering::Equal,
    decreases s.len()-j,
{
    reveal_with_fuel(lex, 2);
    if j < s.len() { reflexive(s,j+1); }
}

pub(super) proof fn found(ids: Seq<u8>, w: int, key: Seq<u8>, a: int, b: int, n: int, q: int)
    requires adjacent(ids,w,n), key.len() == w, 0 <= a <= q < b <= n <= usize::MAX,
        row(ids,w,q) == key,
    ensures search::scalar(ids,w,|s: Seq<u8>| lex(s,key,0),a,b) == Some(q as usize),
{
    let (cut, hit) = partition(ids,w,key,a,b,n);
    reflexive(key,0);
    assert(lex(row(ids,w,q),key,0) == Ordering::Equal);
    assert(hit && cut == q);
    super::graph_lookup::exact(ids,w,|s: Seq<u8>| lex(s,key,0),a,b,cut,hit);
}
}
