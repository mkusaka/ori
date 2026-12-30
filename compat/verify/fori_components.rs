//! F82: restarting component validation at a cached directory boundary.
#![feature(proc_macro_hygiene)]
#[path = "../../crates/fori/index/src/layout/components.rs"]
mod components;
#[path = "../../crates/fori/index/src/layout/prefix.rs"]
mod prefix;
#[path = "../../crates/fori/index/src/layout/validate.rs"]
mod validate;
mod row_validation;
#[path = "../../crates/fori/index/src/stat.rs"]
mod stat;
#[path = "../../crates/fori/index/src/stat_words.rs"]
mod stat_words;
#[path = "../../crates/fori/index/src/flags.rs"]
mod flags;
#[path = "../../crates/fori/index/src/fixed.rs"]
mod fixed;
#[path = "../../crates/fori/index/src/varint.rs"]
mod varint;
#[path = "../../crates/fori/index/src/plain.rs"]
mod plain;
#[path = "../../crates/fori/index/src/layout/header.rs"]
mod header;
#[path = "../../crates/fori/index/src/layout/name.rs"]
mod name;
#[path = "../../crates/fori/index/src/layout/compressed.rs"]
mod compressed;
#[path = "../../crates/fori/index/src/layout/uncompressed.rs"]
mod uncompressed;
#[path = "../../crates/fori/index/src/layout/scan.rs"]
mod scan;
mod plain_validation;
mod plain_driver;
#[path = "../../crates/fori/index/src/layout/arena.rs"]
mod arena;
mod v4_validation;
use stat::StatData;
use components::walk;
use vstd::prelude::*;
verus! {
fn find(s: &[u8]) -> (hit: Option<usize>)
    ensures components::first(s@, hit),
{
    let mut i = 0usize;
    while i < s.len()
        invariant i <= s@.len(), forall|j: int| 0 <= j < i ==> #[trigger] s@[j] != 0 && s@[j] != 47,
        decreases s.len() - i,
    {
        if s[i] == 0 || s[i] == 47 { return Some(i); }
        i += 1;
    }
    None
}

// Replace everything following the last completed directory. This may
// introduce a new error, but it cannot alter validation before the cut.
proof fn replay(s: Seq<u8>, p: int, d: int, n: int, end: usize, level: usize, tail: Seq<u8>)
    requires 0 <= p, 0 <= n, p + n + s.len() <= usize::MAX, 0 <= d <= 128,
        walk(s, p, d, n) == Ok((end, level)),
    ensures p <= end <= p + n + s.len(), d <= level <= 128,
        end == p ==> level == d,
        end > p ==> end > p + n && s[end - p - n - 1] == 47 &&
            walk(s.take(end - p - n) + tail, p, d, n) == walk(tail, end as int, level as int, 0),
        forall|j: int| 0 <= j < s.len() && p + n + j >= end ==> #[trigger] s[j] != 0 && s[j] != 47,
    decreases s.len(),
{
    reveal_with_fuel(walk, 2);
    if s.len() == 0 { return; }
    let rest = s.skip(1);
    if s[0] == 47 {
        replay(rest, p + n + 1, d + 1, 0, end, level, tail);
    } else {
        replay(rest, p, d, n + 1, end, level, tail);
    }
    if end > p {
        let k = end - p - n;
        assert(k > 0);
        let changed = s.take(k) + tail;
        assert(changed[0] == s[0]);
        assert(changed.skip(1) =~= rest.take(k - 1) + tail);
        if k == 1 { assert(changed.skip(1) =~= tail); }
        else { assert(s[k - 1] == rest[k - 2]); }
    }
    assert forall|j: int| 0 <= j < s.len() && p + n + j >= end implies
        #[trigger] s[j] != 0 && s[j] != 47 by {
        if j > 0 { assert(s[j] == rest[j - 1]); }
    }
}

fn check(prev: &[u8], path: &[u8], saved: usize, level: usize, shared: bool)
    -> (ret: Result<(usize, usize), validate::Failure>)
    requires walk(prev@, 0, 0, 0) == Ok((saved, level)),
        shared == (saved <= path@.len() && path@.take(saved as int) == prev@.take(saved as int)),
    ensures ret == walk(path@, 0, 0, 0),
{
    let _ = prev.len();
    let _ = path.len();
    let mut depth = level;
    let start = prefix::reuse(saved, &mut depth, |_: usize| -> (b: bool) ensures b == shared, { shared });
    proof {
        replay(prev@, 0, 0, 0, saved, level, path@.skip(start as int));
        if start == 0 {
            assert(depth == 0);
            assert(path@.skip(0) =~= path@);
        } else {
            assert(start == saved && shared);
            assert(path@.take(start as int) + path@.skip(start as int) =~= path@);
        }
        assert(walk(path@, 0, 0, 0) == walk(path@.skip(start as int), start as int, depth as int, 0));
    }
    let (_, tail) = path.split_at(start);
    let result = components::scan(tail, start, depth, find);
    assert(result == walk(path@, 0, 0, 0));
    if let Ok((end, d)) = result {
        proof {
            replay(path@, 0, 0, 0, end, d, Seq::empty());
            assert(end == 0 || path@[end - 1] == 47);
            assert(end == 0 ==> d == 0);
        }
    }
    result
}
}
