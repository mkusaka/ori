//! F25: index row and directory search keys.
#![feature(proc_macro_hygiene)]
#[path = "../../crates/fori/index/src/layout/bounds.rs"]
mod bounds;
use vstd::prelude::*;
use std::cmp::Ordering;

verus! {
// Lexicographic order, stated using the first unequal byte or a proper prefix.
spec fn lex(a: Seq<u8>, b: Seq<u8>, order: Ordering) -> bool {
    if order == Ordering::Equal { a == b }
    else {
        exists|k: int| 0 <= k <= a.len() && k <= b.len() && #[trigger] a.take(k) == b.take(k) &&
            if order == Ordering::Less {
                k < b.len() && (k == a.len() || a[k] < b[k])
            } else {
                k < a.len() && (k == b.len() || a[k] > b[k])
            }
    }
}

fn virtual_slash(name: &[u8], dir: &[u8], answer: Ordering)
    requires lex(name@.take(if dir@.len() < name@.len() { dir@.len() as int } else { name@.len() as int }), dir@, answer),
{
    let n = dir.len();
    let ghost k = if n < name@.len() { n as int } else { name@.len() as int };
    let ghost head = name@.take(k);
    let ghost key = dir@.push(47u8);
    let result = bounds::directory(name, n, |prefix: &[u8]| -> (o: Ordering)
        requires prefix@ == head,
        ensures o == answer,
    { answer });
    let equal = matches!(answer, Ordering::Equal);
    let inside = bounds::below(name, n, |prefix: &[u8]| -> (yes: bool)
        requires n < name@.len(), name@[n as int] == 47, prefix@ == head,
        ensures yes == equal,
    { equal });
    proof {
        if answer == Ordering::Equal {
            assert(k == n);
            assert(name@.take(k) == key.take(k));
            if name@.len() > n && name@[n as int] == 47 {
                assert(name@.take(k + 1) =~= key.take(k + 1));
                if name@.len() == n + 1 { assert(name@ =~= key); }
            }
        } else {
            let j = choose|j: int| 0 <= j <= head.len() && j <= dir@.len() && #[trigger] head.take(j) == dir@.take(j) &&
                if answer == Ordering::Less {
                    j < dir@.len() && (j == head.len() || head[j] < dir@[j])
                } else {
                    j < head.len() && (j == dir@.len() || head[j] > dir@[j])
                };
            assert(head != dir@);
            assert(name@.take(j) =~= head.take(j));
            assert(key.take(j) =~= dir@.take(j));
            assert(name@.take(j) == key.take(j));
            assert(lex(name@, key, result));
        }
        assert(lex(name@, key, result));
        if n < name@.len() {
            assert(name@.take(n + 1).take(n as int) =~= head);
            assert(key.take(n as int) =~= dir@);
            if inside {
                assert(head == dir@ && name@[n as int] == 47);
                assert(name@.take(n + 1) =~= key);
            }
            if name@.take(n + 1) == key {
                assert(name@[n as int] == key[n as int]);
                assert(head == dir@);
                assert(inside);
            }
        }
        assert(inside <==> key.len() <= name@.len() && name@.take(key.len() as int) == key);
        assert(inside ==> result != Ordering::Less);
    }
}

fn stages(order: Ordering, actual: u8)
    requires actual <= 3,
{
    let left = bounds::before(order, actual, 0);
    let right = bounds::before(order, actual, 4);
    assert(left ==> right);
    assert(!left && right <==> order == Ordering::Equal);
}

fn candidate(order: Ordering, actual: u8, stage: u8)
    requires stage < 255,
{
    let lo = bounds::before(order, actual, stage);
    let hi = bounds::before(order, actual, stage + 1);
    assert(!lo && hi <==> order == Ordering::Equal && actual == stage);
}

}
