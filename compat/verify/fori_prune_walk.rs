//! F220: closure of the production worklist over stored links.
#![feature(proc_macro_hygiene)]
#[path = "../../crates/fori/commands/src/prune/walk.rs"]
mod walk;

use vstd::prelude::*;

verus! {
// A closed set containing the roots contains the last object on every path.
proof fn path_is_live<T>(edges: Set<(T, T)>, live: Set<T>, path: Seq<T>, end: int)
    requires
        0 <= end < path.len(), live.contains(path[0]),
        walk::covered(edges, live, live),
        forall |i: int| 0 <= i < path.len() - 1 ==> #[trigger] edges.contains((path[i], path[i + 1])),
    ensures live.contains(path[end]),
    decreases end,
{
    if end > 0 {
        path_is_live(edges, live, path, end - 1);
        assert(edges.contains((path[end - 1], path[(end - 1) + 1])));
    }
}

fn drain_keeps_reachable<T: Copy, E, W: walk::Walk<T, E>>(
    roots: Vec<T>, state: &mut W, Ghost(path): Ghost<Seq<T>>,
) -> (ret: Result<(), E>)
    requires
        Set::<T>::full() is Some,
        path.len() > 0, roots@.contains(path[0]),
        walk::covered(old(state).edges(), old(state).seen(), old(state).seen()),
        forall |i: int| 0 <= i < path.len() - 1 ==> #[trigger] old(state).edges().contains((path[i], path[i + 1])),
    ensures ret is Ok ==> final(state).seen().contains(path.last()),
{
    let ghost edges = state.edges();
    let ret = walk::drain(roots, state);
    if ret.is_ok() {
        proof { path_is_live(edges, state.seen(), path, path.len() - 1); }
    }
    ret
}

fn stored_type(stored_blob: bool, _claimed_blob: bool) -> (expand: bool)
    ensures expand == !stored_blob,
{
    walk::has_links(stored_blob)
}

fn tree_mode_ignores_claim(claimed_parent: bool, claimed_tree: bool) {
    let parent = walk::commit_edge(false, claimed_parent);
    let tree = walk::commit_edge(false, claimed_tree);
    assert(!parent && !tree);
}
}
