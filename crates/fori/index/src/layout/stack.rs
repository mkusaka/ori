//! Active directories are indexes into a prefix-ordered table, not row ordinals.
#[cfg(verus_only)]
use vstd::prelude::*;

#[cfg_attr(verus_only, verus_verify)]
pub(super) struct Directory {
    pub(super) first: u32,
    pub(super) end: u32,
    pub(super) len: u32,
}

#[cfg_attr(verus_only, verus_spec(
    ensures final(active)@ == old(active)@.push(old(dirs)@.len() as usize),
        final(dirs)@ == old(dirs)@.push(Directory { first: pos, end: count, len }),
))]
#[inline]
pub(super) fn open(dirs: &mut Vec<Directory>, active: &mut Vec<usize>, pos: u32, count: u32, len: u32) {
    active.push(dirs.len());
    dirs.push(Directory { first: pos, end: count, len });
}

#[cfg(verus_only)]
verus! {
    pub(super) open spec fn popped(stack: Seq<usize>, left: nat, i: int) -> bool {
        exists|j: int| left <= j < stack.len() && #[trigger] stack[j] == i
    }

    pub(super) open spec fn valid(dirs: Seq<Directory>, stack: Seq<usize>) -> bool {
        forall|j: int| 0 <= j < stack.len() ==> #[trigger] stack[j] < dirs.len()
    }

    pub(super) open spec fn closed(old_dirs: Seq<Directory>, dirs: Seq<Directory>, stack: Seq<usize>,
        active: Seq<usize>, pos: u32) -> bool {
        &&& active.len() <= stack.len()
        &&& active =~= stack.take(active.len() as int)
        &&& dirs.len() == old_dirs.len()
        &&& forall|i: int| 0 <= i < dirs.len() ==> #[trigger] dirs[i] ==
            if popped(stack, active.len(), i) {
                Directory { end: pos, ..old_dirs[i] }
            } else { old_dirs[i] }
    }

    #[verifier::prophetic]
    pub(super) open spec fn rejected<F: Fn(usize) -> bool>(dirs: Seq<Directory>, stack: Seq<usize>,
        left: nat, shared: F) -> bool {
        forall|j: int| left <= j < stack.len() ==>
            #[trigger] shared.ensures((dirs[stack[j] as int].len as usize,), false)
    }
}

#[cfg_attr(verus_only, verus_spec(ret =>
    requires valid(old(dirs)@, old(active)@), forall|n: usize| #[trigger] shared.requires((n,)),
    ensures closed(old(dirs)@, final(dirs)@, old(active)@, final(active)@, pos),
        rejected(old(dirs)@, old(active)@, final(active)@.len(), shared),
        ret is Some,
        final(active)@.len() == 0 ==> ret == Some(0usize),
        final(active)@.len() > 0 ==> ret->Some_0 == old(dirs)@[final(active)@.last() as int].len &&
            shared.ensures((ret->Some_0,), true),
))]
#[inline]
pub(super) fn close(
    dirs: &mut [Directory],
    active: &mut Vec<usize>,
    pos: u32,
    shared: impl Fn(usize) -> bool,
) -> Option<usize> {
    #[cfg_attr(verus_only, verus_spec(
        invariant
            valid(old(dirs)@, old(active)@),
            closed(old(dirs)@, dirs@, old(active)@, active@, pos),
            rejected(old(dirs)@, old(active)@, active@.len(), shared),
            forall|n: usize| #[trigger] shared.requires((n,)),
        decreases active@.len(),
    ))]
    loop {
        let Some(&i) = active.last() else { return Some(0) };
        #[cfg(verus_only)]
        proof! {
            assert(i == old(active)@[active@.len() - 1]);
            assert(dirs@[i as int].len == old(dirs)@[i as int].len);
        }
        let d = dirs.get_mut(i)?;
        let n = d.len as usize;
        if shared(n) {
            return Some(n);
        }
        d.end = pos;
        active.pop();
        #[cfg(verus_only)]
        proof! {
            let stack = old(active)@;
            let k = active@.len();
            assert(active@ =~= stack.take(k as int));
            assert forall|j: int| 0 <= j < dirs@.len() implies #[trigger] popped(stack, k, j) ==
                (j == i || popped(stack, k + 1, j)) by {
                assert(stack[k as int] == i);
            }
        }
    }
}
