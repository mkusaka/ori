//! F27: index directory stack transitions.
#![feature(proc_macro_hygiene)]
#[path = "../../crates/fori/index/src/layout/stack.rs"]
mod stack;
use stack::Directory;
use vstd::prelude::*;

verus! {
fn push(dirs: &mut Vec<Directory>, active: &mut Vec<usize>, pos: u32, count: u32, len: u32)
    requires stack::valid(old(dirs)@, old(active)@),
    ensures stack::valid(final(dirs)@, final(active)@),
{
    stack::open(dirs, active, pos, count, len);
}

// The cut is the number of ancestors shared with the next row. Entries
// need not be consecutive in the directory table: siblings may have closed.
fn retain(dirs: &mut [Directory], active: &mut Vec<usize>, pos: u32, common: usize, cut: usize)
    -> (ret: Option<usize>)
    requires
        stack::valid(old(dirs)@, old(active)@), cut <= old(active)@.len(),
        forall|j: int| 0 <= j < old(active)@.len() ==>
            (old(dirs)@[#[trigger] old(active)@[j] as int].len <= common <==> j < cut),
    ensures
        stack::valid(final(dirs)@, final(active)@),
        final(dirs)@.len() == old(dirs)@.len(),
        final(active)@ == old(active)@.take(cut as int),
        ret == Some(if cut == 0 { 0usize } else { old(dirs)@[old(active)@[cut - 1] as int].len as usize }),
        forall|i: int| 0 <= i < old(dirs)@.len() && stack::popped(old(active)@, cut as nat, i) ==>
            #[trigger] final(dirs)@[i].end == pos,
        forall|i: int| 0 <= i < old(dirs)@.len() && !stack::popped(old(active)@, cut as nat, i) ==>
            #[trigger] final(dirs)@[i] == old(dirs)@[i],
{
    let shared = |n: usize| -> (yes: bool) ensures yes == (n <= common) { n <= common };
    let result = stack::close(dirs, active, pos, shared);
    proof {
        let k = active@.len();
        if k < cut {
            let n = old(dirs)@[old(active)@[k as int] as int].len;
            assert(n <= common);
            assert(shared.ensures((n as usize,), false));
            assert(false);
        }
        if k > cut {
            assert(active@.last() == old(active)@[k - 1]);
            assert(old(dirs)@[old(active)@[k - 1] as int].len > common);
            assert(false);
        }
        assert(k == cut);
    }
    result
}

fn siblings(first: u32, next: u32, past: u32, parent: u32, child: u32)
    requires first < next < past, 0 < parent < child,
{
    let mut dirs = Vec::<Directory>::new();
    let mut active = Vec::<usize>::new();
    stack::open(&mut dirs, &mut active, first, past, parent);
    stack::open(&mut dirs, &mut active, first, past, child);
    let ghost before = active@;
    let start = retain(dirs.as_mut_slice(), &mut active, next, parent as usize, 1);
    assert(start == Some(parent as usize));
    assert(!stack::popped(before, 1, 0));
    assert(dirs@[0].first == first && dirs@[0].end == past);
    assert(stack::popped(before, 1, 1)) by {
        assert(before[1] == 1);
    }
    assert(dirs@[1].end == next);
    stack::open(&mut dirs, &mut active, next, past, child);
    assert(active@ =~= seq![0usize, 2usize]);
    assert(dirs@[2].first == next && dirs@[2].end == past);
}
}
