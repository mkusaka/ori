//! Which entry of a tree a path in the index belongs to. compat/verify/orders.rs proves what the attributes for Verus say, which other
//! compilers do not see, and that the entries come in the order of trees.

#[cfg(verus_only)]
use vstd::prelude::*;

#[cfg(verus_only)]
verus! {

pub open spec fn no_slash(name: Seq<u8>) -> bool {
    forall|i: int| 0 <= i < name.len() ==> #[trigger] name[i] != 0x2f
}

/// A path is the name of an entry of the tree, and what is behind its slash if the entry is a directory.
pub open spec fn is_split(path: Seq<u8>, name: Seq<u8>, dir: bool, rest: Seq<u8>) -> bool {
    &&& no_slash(name)
    &&& path =~= if dir { name.push(0x2f) + rest } else { name }
}

}

/// The position of the first slash from `start` on.
#[cfg_attr(verus_only, verus_spec(ret =>
    requires
        start <= path.len(),
    ensures
        match ret {
            Some(i) => start <= i < path.len() && path@[i as int] == 0x2f && no_slash(path@.subrange(start as int, i as int)),
            None => no_slash(path@.subrange(start as int, path.len() as int)),
        },
))]
pub fn slash_from(path: &[u8], start: usize) -> Option<usize> {
    let mut i = start;
    #[cfg_attr(verus_only, verus_spec(
        invariant
            start <= i <= path.len(),
            forall|k: int| start <= k < i ==> #[trigger] path@[k] != 0x2f,
        decreases path.len() - i,
    ))]
    while i < path.len() {
        if path[i] == b'/' {
            return Some(i);
        }
        i += 1;
    }
    None
}

/// Up to the first slash, and what comes after it.
#[cfg_attr(verus_only, verus_spec(ret => ensures is_split(path@, ret.0@, ret.1.is_some(), if let Some(rest) = ret.1 { rest@ } else { Seq::empty() })))]
pub fn split_at_slash(path: &[u8]) -> (&[u8], Option<&[u8]>) {
    #[cfg(verus_only)]
    proof! { assert(path@.subrange(0, path.len() as int) =~= path@); }
    match slash_from(path, 0) {
        Some(i) => (&path[..i], Some(&path[i + 1..])),
        None => (path, None),
    }
}
