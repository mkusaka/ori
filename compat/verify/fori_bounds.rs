//! F25: index row and directory search keys.
#![feature(proc_macro_hygiene)]
#[path = "../../crates/fori/index/src/layout/bounds.rs"]
mod bounds;
#[path = "../../crates/fori/index/src/layout/lookup.rs"]
mod lookup;
#[path = "../../crates/fori/index/src/layout/stack.rs"]
mod stack;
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

fn virtual_slash(name: &[u8], dir: &[u8], answer: Ordering) -> (r: (Ordering, bool))
    requires lex(name@.take(if dir@.len() < name@.len() { dir@.len() as int } else { name@.len() as int }), dir@, answer),
    ensures lex(name@, dir@.push(47u8), r.0), r.1 == member(name@, dir@.push(47u8)),
        r.1 ==> r.0 != Ordering::Less,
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
    (result, inside)
}

spec fn member(name: Seq<u8>, key: Seq<u8>) -> bool {
    key.len() <= name.len() && name.take(key.len() as int) == key
}

// A first difference at i fixes the order of the entire suffix.
spec fn smaller(a: Seq<u8>, b: Seq<u8>, i: int) -> bool {
    0 <= i <= a.len() && i < b.len() && a.take(i) == b.take(i) &&
        (i == a.len() || a[i] < b[i])
}

proof fn witness(a: Seq<u8>, b: Seq<u8>, order: Ordering)
    requires lex(a, b, order),
    ensures order == Ordering::Less ==> exists|i: int| smaller(a, b, i),
        order == Ordering::Greater ==> exists|i: int| smaller(b, a, i),
{
    if order != Ordering::Equal {
        let i = choose|k: int| 0 <= k <= a.len() && k <= b.len() && #[trigger] a.take(k) == b.take(k) &&
            if order == Ordering::Less {
                k < b.len() && (k == a.len() || a[k] < b[k])
            } else {
                k < a.len() && (k == b.len() || a[k] > b[k])
            };
        if order == Ordering::Less { assert(smaller(a, b, i)); }
        else { assert(smaller(b, a, i)); }
    }
}

proof fn precedes(a: Seq<u8>, b: Seq<u8>, c: Seq<u8>, i: int, j: int)
    requires smaller(a, b, i), smaller(b, c, j),
    ensures smaller(a, c, if i < j { i } else { j }),
{
    if i < j {
        assert(c.take(j).take(i) =~= c.take(i));
        assert(b.take(j).take(i) =~= b.take(i));
        assert(b.take(j)[i] == c.take(j)[i]);
    } else if j < i {
        assert(a.take(i).take(j) =~= a.take(j));
        assert(b.take(i).take(j) =~= b.take(j));
        assert(a.take(i)[j] == b.take(i)[j]);
    }
}

proof fn exclusive(a: Seq<u8>, b: Seq<u8>, order: Ordering, i: int)
    requires lex(a, b, order), smaller(a, b, i),
    ensures order == Ordering::Less,
{
    witness(a, b, order);
    if order == Ordering::Greater {
        let j = choose|j: int| smaller(b, a, j);
        precedes(a, b, a, i, j);
    }
}

// These are the monotonicity obligations of the two native partition searches.
fn partitions(a: &[u8], b: &[u8], dir: &[u8], left: Ordering, right: Ordering)
    requires lex(a@, b@, Ordering::Less) || a@ == b@,
        lex(a@.take(if dir@.len() < a@.len() { dir@.len() as int } else { a@.len() as int }), dir@, left),
        lex(b@.take(if dir@.len() < b@.len() { dir@.len() as int } else { b@.len() as int }), dir@, right),
{
    let (x, under_a) = virtual_slash(a, dir, left);
    let (y, under_b) = virtual_slash(b, dir, right);
    proof {
        let key = dir@.push(47u8);
        witness(b@, key, y);
        if y == Ordering::Less {
            let j = choose|j: int| smaller(b@, key, j);
            if a@ == b@ { exclusive(a@, key, x, j); }
            else {
                witness(a@, b@, Ordering::Less);
                let i = choose|i: int| smaller(a@, b@, i);
                precedes(a@, b@, key, i, j);
                exclusive(a@, key, x, if i < j { i } else { j });
            }
        }
        assert(y == Ordering::Less ==> x == Ordering::Less);
        if x != Ordering::Less && under_b && !under_a {
            assert(x == Ordering::Greater) by {
                if x == Ordering::Equal { assert(a@.take(key.len() as int) =~= key); }
            }
            witness(a@, key, x);
            let i = choose|i: int| smaller(key, a@, i);
            if i == key.len() { assert(key.take(i) =~= key); }
            assert(i < key.len());
            assert(b@.take(key.len() as int).take(i) =~= b@.take(i));
            assert(b@.take(key.len() as int)[i] == b@[i]);
            assert(smaller(b@, a@, i));
            assert(a@ != b@);
            witness(a@, b@, Ordering::Less);
            let j = choose|j: int| smaller(a@, b@, j);
            precedes(b@, a@, b@, i, j);
            assert(false);
        }
        assert(x != Ordering::Less && under_b ==> under_a);
    }
}

// A table hit needs neither row search. Its range comes from F85.
fn stored(table: &[stack::Directory], slot: usize)
    requires slot < table@.len(),
{
    let result = lookup::range(table, Ok(slot),
        || -> (n: usize) requires false, { 0 },
        |_: usize| -> (n: usize) requires false, { 0 });
    assert(result.start == table@[slot as int].first);
    assert(result.end == table@[slot as int].end);
}

// The two partition points are supplied by the standard library. Quantify
// over a candidate row to check both membership directions at the cuts.
fn fallback(table: &[stack::Directory], insertion: usize, dir: &[u8], name: &[u8], answer: Ordering,
    count: usize, row: usize, at: usize, width: usize)
    requires insertion <= table@.len(), row < count, at <= count, at + width <= count,
        lex(name@.take(if dir@.len() < name@.len() { dir@.len() as int } else { name@.len() as int }), dir@, answer),
        (row < at <==> lex(name@, dir@.push(47u8), Ordering::Less)),
        table@.len() > 0 ==> !member(name@, dir@.push(47u8)),
        table@.len() == 0 && at <= row ==> (row < at + width <==> member(name@, dir@.push(47u8))),
{
    let (order, inside) = virtual_slash(name, dir, answer);
    let compact = table.is_empty();
    let result = lookup::range(table, Err(insertion),
        || -> (n: usize) ensures n == at, { at },
        |base: usize| -> (n: usize) requires compact, base == at, ensures n == width, { width });
    proof {
        let key = dir@.push(47u8);
        if row < at {
            witness(name@, key, Ordering::Less);
            let i = choose|i: int| smaller(name@, key, i);
            exclusive(name@, key, order, i);
        }
        assert(result.start == at && result.start <= result.end <= count);
        assert(!compact ==> result.end == at);
        assert(compact ==> result.end == at + width);
        assert(row < result.start <==> order == Ordering::Less);
        assert(result.start <= row < result.end <==> inside);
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
