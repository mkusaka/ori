//! The new index from the current one and the entries of one `add`. proofs/splice.rs proves what the attributes for Verus say.
#[cfg(verus_only)]
use vstd::prelude::*;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[cfg_attr(verus_only, verus_verify)]
pub enum Take {
    /// The entry of the current index at this position stays as it is.
    Current(usize),
    New(usize),
}

#[cfg_attr(verus_only, verus_verify)]
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Order {
    Before,
    Same,
    After,
}

/// As memcmp, and a prefix comes first.
#[cfg_attr(verus_only, verus_spec(ret => ensures ret == Order::Same <==> a@ == b@))]
pub fn order(a: &[u8], b: &[u8]) -> Order {
    let mut i = 0;
    #[cfg_attr(verus_only, verus_spec(
        invariant i <= a@.len(), i <= b@.len(), forall|k: int| 0 <= k < i ==> a@[k] == b@[k],
        decreases a@.len() - i))]
    while i < a.len() && i < b.len() {
        if a[i] < b[i] {
            return Order::Before;
        }
        if a[i] > b[i] {
            return Order::After;
        }
        i += 1;
    }
    #[cfg(verus_only)]
    proof! { if a@.len() == b@.len() { assert(a@ =~= b@); } }
    if a.len() == b.len() { Order::Same } else if a.len() < b.len() { Order::Before } else { Order::After }
}

/// Which entries the new index has, in order. `current` was read under the lock, both are sorted.
#[cfg_attr(verus_only, verus_spec(ret =>
    ensures
        // nothing that another program has written is lost, unless this `add` is about the same path
        forall|k: int| 0 <= k < current@.len() ==> #[trigger] ret@.contains(Take::Current(k as usize)) || exists|j: int| 0 <= j < new@.len() && #[trigger] new@[j]@ == current@[k]@,
        // and all that was added is there
        forall|k: int| 0 <= k < new@.len() ==> #[trigger] ret@.contains(Take::New(k as usize))))]
pub fn splice(current: &[&[u8]], new: &[&[u8]]) -> Vec<Take> {
    let (mut i, mut j) = (0, 0);
    let mut out = Vec::new();
    #[cfg_attr(verus_only, verus_spec(
        invariant
            i <= current@.len(), j <= new@.len(),
            forall|k: int| 0 <= k < i ==> #[trigger] out@.contains(Take::Current(k as usize)) || exists|m: int| 0 <= m < new@.len() && #[trigger] new@[m]@ == current@[k]@,
            forall|k: int| 0 <= k < j ==> #[trigger] out@.contains(Take::New(k as usize)),
        decreases current@.len() - i + new@.len() - j))]
    while i < current.len() || j < new.len() {
        let at = if i == current.len() { Order::After } else if j == new.len() { Order::Before } else { order(current[i], new[j]) };
        #[cfg(verus_only)]
        proof_decl! { let ghost before = out@; }
        let take = match at { Order::Before => Take::Current(i), _ => Take::New(j) };
        out.push(take);
        #[cfg(verus_only)]
        proof! {
            assert(out@[before.len() as int] == take);
            assert forall|t: Take| before.contains(t) implies #[trigger] out@.contains(t) by {
                let n = choose|n: int| 0 <= n < before.len() && before[n] == t;
                assert(out@[n] == t);
            }
        }
        match at {
            Order::Before => i += 1,
            Order::Same => { i += 1; j += 1; }
            Order::After => j += 1,
        }
    }
    out
}
