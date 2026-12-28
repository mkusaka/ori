//! Propagation from one popped commit to its effective parents.
#[cfg(verus_only)]
use vstd::prelude::*;

#[cfg_attr(verus_only, verus_verify)]
pub const PARENT1: u32 = 1 << 16;
#[cfg_attr(verus_only, verus_verify)]
pub const PARENT2: u32 = 1 << 17;
#[cfg_attr(verus_only, verus_verify)]
pub const STALE: u32 = 1 << 18;

/// A fresh common mark makes the parents stale, not the commit itself.
#[cfg_attr(verus_only, verus_spec(ret =>
    ensures
        ret.0 == (bits & PARENT1 != 0 && bits & PARENT2 != 0 && bits & STALE == 0),
        ret.1 & PARENT1 == bits & PARENT1,
        ret.1 & PARENT2 == bits & PARENT2,
        (ret.1 & STALE != 0) == (bits & STALE != 0 || ret.0),
        ret.1 & !(PARENT1 | PARENT2 | STALE) == 0,
))]
pub fn classify(bits: u32) -> (bool, u32) {
    let mut flags = bits & (PARENT1 | PARENT2 | STALE);
    let common = flags == PARENT1 | PARENT2;
    if common {
        flags |= STALE;
    }
    #[cfg(verus_only)]
    proof! {
        assert(common == (bits & PARENT1 != 0 && bits & PARENT2 != 0 && bits & STALE == 0)
            && flags & PARENT1 == bits & PARENT1 && flags & PARENT2 == bits & PARENT2
            && (flags & STALE != 0) == (bits & STALE != 0 || common)
            && flags & !(PARENT1 | PARENT2 | STALE) == 0) by(bit_vector)
            requires common == (bits & (PARENT1 | PARENT2 | STALE) == PARENT1 | PARENT2),
                flags == (if common { (bits & (PARENT1 | PARENT2 | STALE)) | STALE } else { bits & (PARENT1 | PARENT2 | STALE) });
    }
    (common, flags)
}

#[cfg(verus_only)]
verus! {
pub trait Parents {
    type Id: Copy;
    spec fn left(&self) -> Set<Self::Id>;
    spec fn count(&self) -> nat;
    spec fn done(&self, mask: u32) -> Set<Self::Id>;
    fn next(&mut self) -> (p: Option<Self::Id>)
        ensures
            forall|m: u32| final(self).done(m) == old(self).done(m),
            match p {
                None => old(self).left().is_empty(),
                Some(x) => old(self).left() == final(self).left().insert(x)
                    && final(self).count() < old(self).count(),
            };
    fn has(&self, p: Self::Id, mask: u32) -> (b: bool)
        ensures b == self.done(mask).contains(p);
    fn parse(&self, p: Self::Id) -> bool;
    fn put(&mut self, p: Self::Id, mask: u32)
        ensures final(self).left() == old(self).left(), final(self).count() == old(self).count(),
            final(self).done(mask) == old(self).done(mask).insert(p);
}
}

#[cfg(not(verus_only))]
pub trait Parents {
    type Id: Copy;
    fn next(&mut self) -> Option<Self::Id>;
    fn has(&self, p: Self::Id, mask: u32) -> bool;
    fn parse(&self, p: Self::Id) -> bool;
    fn put(&mut self, p: Self::Id, mask: u32);
}

#[cfg_attr(verus_only, verus_spec(ret =>
    ensures match ret {
        None => final(ps).done(mask) =~= old(ps).done(mask).union(old(ps).left()),
        Some(p) => old(ps).left().contains(p) && !final(ps).done(mask).contains(p),
    },
))]
pub fn propagate<P: Parents>(ps: &mut P, mask: u32) -> Option<P::Id> {
    #[cfg_attr(verus_only, verus_spec(
        invariant
            ps.done(mask).union(ps.left()) =~= old(ps).done(mask).union(old(ps).left()),
            ps.left().subset_of(old(ps).left()),
        decreases ps.count(),
    ))]
    loop {
        let p = ps.next()?;
        if ps.has(p, mask) {
            continue;
        }
        if !ps.parse(p) {
            return Some(p);
        }
        ps.put(p, mask);
    }
}
