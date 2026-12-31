//! Parent admission for one decoded row and exclusive EDGE ownership across a layer.
use super::parents::{self, HIGH, NONE, legal, marked, shape};
use vstd::prelude::*;

verus! {
type Row = (u32, u32);
type Word = [u8; 4];

pub(super) open spec fn parent(w: Word) -> int {
    (w[0] as int % 128)*16777216 + w[1] as int*65536 + w[2] as int*256 + w[3] as int
}

pub(super) open spec fn direct(p: u32, start: int, i: int, end: int) -> bool {
    p >= NONE || legal(p as int, start, i, end)
}

pub(super) open spec fn admitted(r: Row, words: Seq<Word>, start: int, i: int, end: int) -> bool {
    &&& shape(r.0, r.1)
    &&& direct(r.0, start, i, end) && direct(r.1, start, i, end)
    &&& forall|j: int| 0 <= j < words.len() ==> legal(parent(#[trigger] words[j]), start, i, end)
}

// Witness the two filtered direct fields followed by the borrowed EDGE words.
// Both validators use the same production header and position predicates.
pub(super) fn admit(r: Row, words: &[Word], start: usize, i: usize, end: usize) -> (ok: bool)
    ensures ok == admitted(r, words@, start as int, i as int, end as int),
{
    if !parents::header(r.0, r.1) { return false; }
    if r.0 < NONE && parents::invalid(r.0 as usize, start, i, end) { return false; }
    if r.1 < NONE && parents::invalid(r.1 as usize, start, i, end) { return false; }
    let mut j = 0;
    while j < words.len()
        invariant j <= words@.len(),
            shape(r.0, r.1), direct(r.0, start as int, i as int, end as int),
            direct(r.1, start as int, i as int, end as int),
            forall|k: int| 0 <= k < j ==> legal(parent(#[trigger] words@[k]), start as int, i as int, end as int),
        decreases words@.len() - j,
    {
        let w = words[j];
        let raw = u32::from(w[0])*16777216 + u32::from(w[1])*65536 + u32::from(w[2])*256 + u32::from(w[3]);
        let pos = parents::position(raw) as usize;
        assert(pos == parent(w));
        if parents::invalid(pos, start, i, end) { return false; }
        j += 1;
    }
    true
}

spec fn segment(r: Row, words: Seq<Word>, a: int, b: int) -> bool {
    &&& 0 <= a <= b <= words.len()
    &&& if r.1 < HIGH { a == b } else {
        &&& a == r.1 - HIGH && a < b
        &&& marked(words, b-1)
        &&& forall|j: int| a <= j < b-1 ==> !#[trigger] marked(words, j)
    }
}

// Re-read the list at its encoded pointer, not at the expected cursor.
fn step(r: Row, words: &[Word], cursor: usize, start: usize, i: usize, end: usize) -> (out: Option<usize>)
    requires cursor <= words@.len(), words@.len()*4 <= usize::MAX,
    ensures out is Some ==> {
        let b = out->Some_0 as int;
        &&& segment(r, words@, cursor as int, b)
        &&& admitted(r, words@.subrange(cursor as int, b), start as int, i as int, end as int)
    },
{
    let index = if r.1 >= HIGH { parents::position(r.1) as usize } else { cursor };
    let (_, tail) = words.split_at_checked(index)?;
    let len = if r.1 >= HIGH { parents::list(tail)? } else { 0 };
    let (extra, _) = tail.split_at(len / 4);
    if !parents::header(r.0, r.1) { return None; }
    let next = parents::advance(cursor, r.1, len)?;
    if !admit(r, extra, start, i, end) { return None; }
    proof {
        assert(index == cursor);
        assert(extra@ =~= words@.subrange(cursor as int, next as int));
        if r.1 >= HIGH {
            assert(marked(words@, next-1));
            assert forall|j: int| cursor <= j < next-1 implies !#[trigger] marked(words@, j) by {
                assert(!marked(tail@, j-cursor));
            }
        }
    }
    Some(next)
}

spec fn owns(cuts: Seq<usize>, i: int, word: int) -> bool {
    cuts[i] <= word < cuts[i+1]
}

spec fn history(rows: Seq<Row>, words: Seq<Word>, cuts: Seq<usize>, start: int, end: int, i: int) -> bool {
    let a = cuts[i] as int;
    let b = cuts[i+1] as int;
    &&& segment(rows[i], words, a, b)
    &&& admitted(rows[i], words.subrange(a, b), start, i, end)
}

// A zero-length interval (a direct row) owns nothing. Each nonempty
// interval starts exactly where the preceding one stopped.
proof fn unique(cuts: Seq<usize>, n: int, word: int)
    requires 0 <= n < cuts.len(), cuts[0] == 0, 0 <= word < cuts[n],
        forall|i: int| 0 <= i < n ==> #[trigger] cuts[i] <= cuts[i+1],
    ensures exists|i: int| 0 <= i < n && #[trigger] owns(cuts, i, word)
        && forall|j: int| 0 <= j < n && #[trigger] owns(cuts, j, word) ==> i == j,
    decreases n,
{
    if word < cuts[n-1] {
        unique(cuts, n-1, word);
        let i = choose|i: int| 0 <= i < n-1 && #[trigger] owns(cuts, i, word)
            && forall|j: int| 0 <= j < n-1 && #[trigger] owns(cuts, j, word) ==> i == j;
        assert forall|j: int| 0 <= j < n && #[trigger] owns(cuts, j, word) implies i == j by {};
    } else {
        assert(owns(cuts, n-1, word));
        assert forall|j: int| 0 <= j < n && #[trigger] owns(cuts, j, word) implies n-1 == j by {
            if j < n-1 { ordered(cuts, j+1, n-1); }
        }
    }
}

proof fn ordered(cuts: Seq<usize>, a: int, b: int)
    requires 0 <= a <= b < cuts.len(), forall|i: int| 0 <= i < b ==> #[trigger] cuts[i] <= cuts[i+1],
    ensures cuts[a] <= cuts[b],
    decreases b-a,
{
    if a < b { ordered(cuts, a, b-1); }
}

spec fn covered(rows: Seq<Row>, words: Seq<Word>, start: int, end: int, cuts: Seq<usize>) -> bool {
    &&& cuts.len() == rows.len()+1 && cuts[0] == 0 && cuts.last() == words.len()
    &&& forall|k: int| 0 <= k < rows.len() ==> #[trigger] history(rows, words, cuts, start, end, k)
}

fn check(rows: &[Row], words: &[Word], bytes: usize, start: usize, end: usize, q: usize) -> (ok: bool)
    requires start + rows@.len() == end <= NONE, words@.len() == bytes / 4,
    ensures ok ==> bytes == words@.len()*4,
        ok ==> exists|cuts: Seq<usize>| #[trigger] covered(rows@, words@, start as int, end as int, cuts),
{
    let mut i = 0;
    let mut cursor = 0;
    let ghost mut cuts = seq![0usize];
    while i < rows.len()
        invariant i <= rows@.len(), start + rows@.len() == end <= NONE, words@.len() == bytes / 4,
            cursor <= words@.len(), cuts.len() == i+1, cuts[0] == 0, cuts[i as int] == cursor,
            forall|k: int| 0 <= k < i ==> #[trigger] history(rows@, words@, cuts, start as int, end as int, k),
        decreases rows@.len() - i,
    {
        let Some(next) = step(rows[i], words, cursor, start, i, end) else { return false };
        proof {
            let old = cuts;
            cuts = cuts.push(next);
            assert forall|k: int| 0 <= k <= i implies #[trigger] history(rows@, words@, cuts, start as int, end as int, k) by {
                if k < i { assert(history(rows@, words@, old, start as int, end as int, k)); }
            }
        }
        cursor = next;
        i += 1;
    }
    if !parents::complete(cursor, bytes) { return false; }
    proof {
        assert forall|k: int| 0 <= k < i implies #[trigger] cuts[k] <= cuts[k+1] by {
            assert(history(rows@, words@, cuts, start as int, end as int, k));
        }
        assert(covered(rows@, words@, start as int, end as int, cuts));
        if q < words.len() {
            unique(cuts, i as int, q as int);
            let k = choose|k: int| 0 <= k < i && #[trigger] owns(cuts, k, q as int)
                && forall|j: int| 0 <= j < i && #[trigger] owns(cuts, j, q as int) ==> k == j;
            assert(history(rows@, words@, cuts, start as int, end as int, k));
            assert(rows@[k].1 >= HIGH);
            assert(legal(parent(words@[q as int]), start as int, k, end as int)) by {
                let list = words@.subrange(cuts[k] as int, cuts[k+1] as int);
                assert(list[q - cuts[k]] == words@[q as int]);
            }
        }
    }
    true
}
}
