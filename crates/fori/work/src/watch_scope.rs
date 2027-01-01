//! Select worktree components in the spelling-independent watcher scope.
#[cfg(verus_only)]
use vstd::prelude::*;

#[cfg(verus_only)]
verus! {
pub open spec fn folded(b: u8) -> u8 {
    if 65 <= b && b <= 90 { (b + 32) as u8 } else { b }
}
pub open spec fn aliases(a: Seq<u8>, b: Seq<u8>) -> bool {
    a.len() == b.len() && forall |i: int| 0 <= i < a.len() ==> folded(#[trigger] a[i]) == folded(b[i])
}
pub open spec fn prefix(head: Seq<u8>, path: Seq<u8>) -> bool {
    head.len() <= path.len() && aliases(head, path.take(head.len() as int))
        && (head.len() == path.len() || path[head.len() as int] == 47)
}
pub open spec fn reports(roots: Seq<Vec<u8>>, path: Seq<u8>) -> bool {
    exists |i: int| 0 <= i < roots.len() && prefix(#[trigger] roots[i]@, path)
}
}

#[cfg_attr(verus_only, verus_spec(ret => ensures ret == folded(byte)))]
#[inline]
fn fold(byte: u8) -> u8 {
    match byte {
        b'A'..=b'Z' => byte + 32,
        _ => byte,
    }
}

#[cfg_attr(verus_only, verus_spec(ret => ensures ret == aliases(a@, b@)))]
fn aliases_ascii(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut i = 0;
    #[cfg_attr(verus_only, verus_spec(invariant
        i <= a@.len(), a@.len() == b@.len(),
        forall |j: int| 0 <= j < i ==> folded(#[trigger] a@[j]) == folded(b@[j]),
        decreases a@.len() - i,
    ))]
    while i < a.len() {
        if fold(a[i]) != fold(b[i]) {
            return false;
        }
        i += 1;
    }
    true
}

#[cfg_attr(verus_only, verus_spec(ret => ensures ret == prefix(head@, path@)))]
fn contains(head: &[u8], path: &[u8]) -> bool {
    let Some((prefix, tail)) = path.split_at_checked(head.len()) else { return false };
    (tail.is_empty() || tail[0] == b'/') && aliases_ascii(head, prefix)
}

#[cfg_attr(verus_only, verus_spec(ret => ensures ret == reports(roots@, root@)))]
pub fn watch_reports(roots: &[Vec<u8>], root: &[u8]) -> bool {
    let mut i = 0;
    #[cfg_attr(verus_only, verus_spec(invariant
        i <= roots@.len(),
        forall |j: int| 0 <= j < i ==> !prefix(#[trigger] roots@[j]@, root@),
        decreases roots@.len() - i,
    ))]
    while i < roots.len() {
        if contains(roots[i].as_slice(), root) {
            #[cfg(verus_only)]
            proof! { assert(prefix(roots@[i as int]@, root@)); }
            return true;
        }
        i += 1;
    }
    false
}

#[cfg_attr(verus_only, verus_spec(ret =>
    ensures
        ret ==> reports(final(roots)@, path@),
        !ret ==> final(roots)@ == old(roots)@,
        final(roots)@.take(old(roots)@.len() as int) == old(roots)@,
))]
pub fn watch_include(roots: &mut Vec<Vec<u8>>, path: &[u8], limit: usize) -> bool {
    if watch_reports(roots.as_slice(), path) {
        return true;
    }
    if path.is_empty() || roots.len() >= limit {
        return false;
    }
    let mut name = Vec::with_capacity(path.len());
    let mut i = 0;
    #[cfg_attr(verus_only, verus_spec(invariant
        i <= path@.len(), name@ == path@.take(i as int),
        decreases path@.len() - i,
    ))]
    while i < path.len() {
        name.push(path[i]);
        i += 1;
    }
    #[cfg(verus_only)]
    proof! {
        assert(path@.take(path@.len() as int) =~= path@);
        assert(prefix(name@, path@));
    }
    #[cfg(verus_only)]
    let index = roots.len();
    roots.push(name);
    #[cfg(verus_only)]
    proof! { assert(prefix(roots@[index as int]@, path@)); }
    true
}
