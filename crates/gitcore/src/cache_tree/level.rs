//! Which entry of a tree a path in the index belongs to. compat/verify/orders.rs proves what the attributes for Verus say, which other
//! compilers do not see, and that the entries come in the order of trees.

#[cfg(verus_only)]
use {crate::is_split, vstd::prelude::*};

/// Up to the first slash, and what comes after it.
#[cfg_attr(verus_only, verus_spec(ret => ensures is_split(path@, ret.0@, ret.1.is_some(), if let Some(rest) = ret.1 { rest@ } else { Seq::empty() })))]
pub fn split_at_slash(path: &[u8]) -> (&[u8], Option<&[u8]>) {
    let mut i = 0;
    #[cfg_attr(verus_only, verus_spec(
        invariant i <= path.len(), forall|j: int| 0 <= j < i ==> #[trigger] path@[j] != 0x2f,
        decreases path.len() - i,
    ))]
    while i < path.len() {
        if path[i] == b'/' {
            return (&path[..i], Some(&path[i + 1..]));
        }
        i += 1;
    }
    (path, None)
}
