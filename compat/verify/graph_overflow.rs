//! Size in discovery order, assign GDO2 ordinals in output order.
use super::dates;
use super::graph_words::{diagnose, emit, read};
use vstd::prelude::*;

verus! {
pub(super) type Row = (u64,u64); // original timestamp, corrected date

pub(super) open spec fn delta(r: Row) -> int { r.1 - r.0 % 0x4_0000_0000 }

spec fn weight(r: Row) -> int { if delta(r) >= 0x8000_0000 { 1 } else { 0 } }

#[verifier::opaque]
pub(super) closed spec fn count(s: Seq<Row>) -> int
    decreases s.len(),
{
    if s.len() == 0 { 0 } else { count(s.drop_last()) + weight(s.last()) }
}

pub(super) proof fn bound(s: Seq<Row>)
    ensures count(s) <= s.len(),
    decreases s.len(),
{
    reveal(count);
    if s.len() > 0 { bound(s.drop_last()); }
}

proof fn remove(s: Seq<Row>, i: int)
    requires 0 <= i < s.len(),
    ensures count(s) == count(s.remove(i)) + weight(s[i]),
    decreases s.len(),
{
    reveal(count);
    if i+1 == s.len() {
        assert(s.remove(i) =~= s.drop_last());
    } else {
        remove(s.drop_last(),i);
        assert(s.remove(i).drop_last() =~= s.drop_last().remove(i));
        assert(s.remove(i).last() == s.last());
    }
}

// Equal tuples may belong to different commits. Removing just one occurrence
// keeps multiplicity, unlike a set of dates or offsets.
proof fn permuted(s: Seq<Row>, t: Seq<Row>)
    requires s.len() == t.len(), s.to_multiset() == t.to_multiset(),
    ensures count(s) == count(t),
    decreases s.len(),
{
    broadcast use vstd::seq_lib::group_to_multiset_ensures;
    reveal(count);
    if s.len() > 0 {
        let r = s.last();
        assert(s.contains(r));
        assert(s.to_multiset().count(r) > 0);
        assert(t.contains(r));
        let i = choose|i: int| 0 <= i < t.len() && t[i] == r;
        assert(s.drop_last() =~= s.remove(s.len()-1));
        assert(s.drop_last().to_multiset() =~= t.remove(i).to_multiset());
        permuted(s.drop_last(),t.remove(i));
        remove(t,i);
    }
}

spec fn rank(s: Seq<Row>, i: int) -> int { count(s.take(i)) }

proof fn step(s: Seq<Row>, i: int)
    requires 0 <= i < s.len(),
    ensures rank(s,i+1) == rank(s,i) + weight(s[i]),
{
    assert(s.take(i+1).drop_last() =~= s.take(i));
    assert(s.take(i+1).last() == s[i]);
    reveal(count);
}

proof fn ordered(s: Seq<Row>, i: int, j: int)
    requires 0 <= i <= j <= s.len(),
    ensures rank(s,i) <= rank(s,j),
        i < j && weight(s[i]) == 1 ==> rank(s,i) < rank(s,j),
    decreases j-i,
{
    if i < j {
        step(s,i);
        ordered(s,i+1,j);
    }
}

// Walk back to the row that advanced the cursor past an arbitrary slot.
proof fn owner(s: Seq<Row>, n: int, k: int) -> (i: int)
    requires 0 <= n <= s.len(), 0 <= k < rank(s,n),
    ensures 0 <= i < n, weight(s[i]) == 1, rank(s,i) == k,
        forall|j: int| 0 <= j < n && weight(#[trigger] s[j]) == 1 && rank(s,j) == k ==> j == i,
    decreases n,
{
    if n == 0 { reveal(count); assert(false); }
    step(s,n-1);
    let i = if k < rank(s,n-1) { owner(s,n-1,k) } else { n-1 };
    assert forall|j: int| 0 <= j < n && weight(#[trigger] s[j]) == 1 && rank(s,j) == k implies j == i by {
        if j < i { ordered(s,j,i); }
        if j > i { ordered(s,i,j); }
    }
    i
}

pub(super) open spec fn valid(s: Seq<Row>) -> bool {
    forall|i: int| 0 <= i < s.len() ==> delta(#[trigger] s[i]) >= 0
}

fn size(rows: &[Row]) -> (total: usize)
    requires valid(rows@),
    ensures total == count(rows@), total <= rows@.len(),
{
    let mut total = 0usize;
    let mut i = 0;
    proof { reveal(count); assert(rank(rows@,0) == 0); }
    while i < rows.len()
        invariant valid(rows@), total == rank(rows@,i as int), total <= i <= rows@.len(),
        decreases rows@.len()-i,
    {
        let (stamp,date) = rows[i];
        let d = dates::offset(stamp,date).unwrap();
        proof { step(rows@,i as int); }
        if dates::indirect(d) { total += 1; }
        i += 1;
    }
    assert(rows@.take(i as int) =~= rows@);
    total
}

// Every pointer names exactly the rank of its own row. The rank is below
// the written prefix even if all subsequent rows use direct dates.
spec fn stored(s: Seq<Row>, words: Seq<u32>, wide: Seq<u64>, i: int) -> bool {
    let k = rank(s,i);
    if weight(s[i]) == 0 { words[i] == delta(s[i]) }
    else {
        &&& words[i] == 0x8000_0000 + k
        &&& 0 <= k < wide.len()
        &&& wide[k] == delta(s[i])
    }
}

pub(super) closed spec fn history(s: Seq<Row>, words: Seq<u32>, wide: Seq<u64>) -> bool {
    &&& words.len() <= s.len()
    &&& wide.len() == rank(s,words.len() as int)
    &&& forall|i: int| 0 <= i < words.len() ==> #[trigger] stored(s,words,wide,i)
}

fn append(rows: &[Row], total: usize, words: &mut Vec<u32>, wide: &mut Vec<u64>)
    requires valid(rows@), total == count(rows@), total < 0x8000_0000, total*8 <= usize::MAX,
        history(rows@,old(words)@,old(wide)@), old(words)@.len() < rows@.len(),
    ensures history(rows@,final(words)@,final(wide)@), final(words)@.len() == old(words)@.len()+1,
{
    let i = words.len();
    let (stamp,date) = rows[i];
    proof {
        assert(rows@.take(rows@.len() as int) =~= rows@);
        ordered(rows@,i as int,rows@.len() as int);
        step(rows@,i as int);
    }
    let word = emit(stamp,date,total,wide);
    words.push(word);
    assert forall|j: int| 0 <= j < words@.len() implies #[trigger] stored(rows@,words@,wide@,j) by {
        if j < i { assert(stored(rows@,old(words)@,old(wide)@,j)); }
    }
}

pub(super) closed spec fn covered(s: Seq<Row>, words: Seq<u32>, wide: Seq<u64>, k: int) -> bool {
    exists|i: int| 0 <= i < words.len() && #[trigger] words[i] == 0x8000_0000+k &&
        wide[k] == delta(s[i]) &&
        forall|j: int| 0 <= j < words.len() && #[trigger] words[j] == 0x8000_0000+k ==> j == i
}

proof fn coverage(s: Seq<Row>, words: Seq<u32>, wide: Seq<u64>)
    requires history(s,words,wide),
    ensures forall|k: int| 0 <= k < wide.len() ==> #[trigger] covered(s,words,wide,k),
{
    assert forall|k: int| 0 <= k < wide.len() implies #[trigger] covered(s,words,wide,k) by {
        let i = owner(s,words.len() as int,k);
        assert(stored(s,words,wide,i));
        assert forall|j: int| 0 <= j < words.len() && #[trigger] words[j] == 0x8000_0000+k implies j == i by {
            assert(stored(s,words,wide,j));
        }
        assert(words[i] == 0x8000_0000+k);
    }
}

pub(super) fn encode(discovery: &[Row], rows: &[Row]) -> (out: (Vec<u32>,Vec<u64>))
    requires valid(discovery@), valid(rows@), discovery@.len() == rows@.len(),
        discovery@.to_multiset() == rows@.to_multiset(), rows@.len() < 0x8000_0000,
        count(rows@)*8 <= usize::MAX,
    ensures history(rows@,out.0@,out.1@), out.0@.len() == rows@.len(),
        out.1@.len() == count(discovery@), out.1@.len()*8 <= usize::MAX,
        forall|k: int| 0 <= k < out.1@.len() ==> #[trigger] covered(rows@,out.0@,out.1@,k),
{
    let total = size(discovery);
    proof { permuted(discovery@,rows@); reveal(count); assert(rank(rows@,0) == 0); }
    let mut words = Vec::new();
    let mut wide = Vec::new();
    while words.len() < rows.len()
        invariant valid(rows@), total == count(rows@), total < 0x8000_0000, total*8 <= usize::MAX,
            history(rows@,words@,wide@),
        decreases rows@.len()-words@.len(),
    {
        append(rows,total,&mut words,&mut wide);
    }
    assert(rows@.take(words@.len() as int) =~= rows@);
    assert(wide.len() == total);
    proof { coverage(rows@,words@,wide@); }
    (words,wide)
}

pub(super) fn lookup(rows: &[Row], words: &[u32], wide: &[u64], q: usize, stamp: u64)
    -> (result: Option<u64>)
    requires valid(rows@), history(rows@,words@,wide@), q < words@.len(),
        wide@.len()*8 <= usize::MAX, stamp == rows@[q as int].0 % 0x4_0000_0000,
    ensures result == Some(rows@[q as int].1),
{
    assert(stored(rows@,words@,wide@,q as int));
    let word = words[q];
    let bad = diagnose(0,wide.len()*8,word);
    assert(!bad);
    read(stamp,word,wide)
}

fn check(discovery: &[Row], rows: &[Row], q: usize) -> (result: Option<u64>)
    requires valid(discovery@), valid(rows@), discovery@.len() == rows@.len(),
        discovery@.to_multiset() == rows@.to_multiset(), q < rows@.len() < 0x8000_0000,
        count(rows@)*8 <= usize::MAX,
    ensures result == Some(rows@[q as int].1),
{
    let (words,wide) = encode(discovery,rows);
    let stamp = dates::time(rows[q].0);
    lookup(rows,&words,&wide,q,stamp)
}
}
