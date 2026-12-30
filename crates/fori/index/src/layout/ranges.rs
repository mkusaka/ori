//! Open one range for each new directory in a row, after closing old ranges.
#[cfg(verus_only)]
use super::components::walk;
use super::{
    stack::{self, Directory},
    validate::{self, Failure},
};
#[cfg(verus_only)]
use vstd::prelude::*;

#[cfg(verus_only)]
verus! {
    pub(super) open spec fn slashes(s: Seq<u8>, n: int) -> Seq<int>
        decreases n,
    {
        if n <= 0 { Seq::empty() } else {
            let prev = slashes(s, n - 1);
            if s[n - 1] == 47 { prev.push(n - 1) } else { prev }
        }
    }

    pub(super) open spec fn added(before: Seq<Directory>, stack: Seq<usize>, dirs: Seq<Directory>,
        active: Seq<usize>, hits: Seq<int>, start: usize, pos: u32, count: u32) -> bool {
        &&& dirs.len() == before.len() + hits.len()
        &&& active.len() == stack.len() + hits.len()
        &&& dirs.take(before.len() as int) == before
        &&& active.take(stack.len() as int) == stack
        &&& forall|j: int| 0 <= j < hits.len() ==> {
            &&& #[trigger] active[stack.len() + j] == before.len() + j
            &&& dirs[before.len() + j].first == pos
            &&& dirs[before.len() + j].end == count
            &&& dirs[before.len() + j].len == start + hits[j] + 1
        }
    }

    proof fn append(before: Seq<Directory>, stack: Seq<usize>, dirs: Seq<Directory>,
        active: Seq<usize>, hits: Seq<int>, start: usize, pos: u32, count: u32, n: int)
        requires added(before, stack, dirs, active, hits, start, pos, count),
            dirs.len() <= usize::MAX, 0 <= start + n + 1 <= u32::MAX,
        ensures added(before, stack,
            dirs.push(Directory { first: pos, end: count, len: (start + n + 1) as u32 }),
            active.push(dirs.len() as usize), hits.push(n), start, pos, count),
    {
        let d = dirs.push(Directory { first: pos, end: count, len: (start + n + 1) as u32 });
        let a = active.push(dirs.len() as usize);
        assert(d.take(before.len() as int) =~= dirs.take(before.len() as int));
        assert(a.take(stack.len() as int) =~= active.take(stack.len() as int));
        assert forall|j: int| 0 <= j < hits.len() + 1 implies {
            &&& #[trigger] a[stack.len() + j] == before.len() + j
            &&& d[before.len() + j].first == pos
            &&& d[before.len() + j].end == count
            &&& d[before.len() + j].len == start + hits.push(n)[j] + 1
        } by {
            if j < hits.len() { assert(active[stack.len() + j] == before.len() + j); }
        }
    }
}

#[cfg_attr(verus_only, verus_spec(ret =>
    requires start + tail@.len() <= u32::MAX, old(active)@.len() <= 128,
    ensures ({
        let w = walk(tail@, start as int, old(active)@.len() as int, 0);
        &&& ret is Ok <==> w is Ok
        &&& ret is Err ==> w == Err(ret->Err_0)
        &&& ret is Ok ==> w->Ok_0.1 == final(active)@.len() <= 128
        &&& ret is Ok ==> w->Ok_0.0 == (if final(active)@.len() == old(active)@.len() {
            start as int
        } else { final(dirs)@.last().len as int })
        &&& ret is Ok ==> added(old(dirs)@, old(active)@, final(dirs)@, final(active)@,
            slashes(tail@, tail@.len() as int), start, pos, count)
    }),
))]
#[inline]
pub(super) fn scan(
    dirs: &mut Vec<Directory>,
    active: &mut Vec<usize>,
    tail: &[u8],
    start: usize,
    pos: u32,
    count: u32,
) -> Result<(), Failure> {
    let mut component = start;
    let mut i = 0;
    #[cfg(verus_only)]
    proof! {
        assert(tail@.skip(0) =~= tail@);
        assert(dirs@.take(dirs@.len() as int) =~= dirs@);
        assert(active@.take(active@.len() as int) =~= active@);
    }
    #[cfg_attr(verus_only, verus_spec(
        invariant i <= tail@.len(), start + tail@.len() <= u32::MAX,
            start <= component <= start + i, old(active)@.len() <= active@.len() <= 128,
            active@.len() == old(active)@.len() ==> component == start,
            active@.len() > old(active)@.len() ==> dirs@.len() > 0 && component == dirs@.last().len,
            walk(tail@, start as int, old(active)@.len() as int, 0) ==
                walk(tail@.skip(i as int), component as int, active@.len() as int, start + i - component),
            added(old(dirs)@, old(active)@, dirs@, active@, slashes(tail@, i as int), start, pos, count),
        decreases tail@.len() - i,
    ))]
    while i < tail.len() {
        let byte = tail[i];
        #[cfg(verus_only)]
        proof! {
            let rest = tail@.skip(i as int);
            assert(rest[0] == byte);
            assert(rest.skip(1) =~= tail@.skip(i + 1));
            reveal_with_fuel(walk, 2);
            reveal_with_fuel(slashes, 2);
        }
        if matches!(byte, 0 | b'/') {
            component = validate::separator(component, start + i, byte, active.len())?;
            #[cfg(verus_only)]
            let _ = dirs.len();
            #[cfg(verus_only)]
            proof! {
                append(old(dirs)@, old(active)@, dirs@, active@, slashes(tail@, i as int), start, pos, count, i as int);
            }
            stack::open(dirs, active, pos, count, component as u32);
        }
        i += 1;
    }
    Ok(())
}
