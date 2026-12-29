//! Local paint transitions. Older marks are stale, not live common ancestors.
#[cfg(verus_only)]
use vstd::prelude::*;

#[cfg_attr(verus_only, verus_verify)]
#[derive(Clone, Copy, Eq, PartialEq)]
pub(super) enum Side {
    Left,
    Right,
    Common,
    Older,
}

#[cfg_attr(verus_only, verus_verify)]
#[derive(Clone, Copy, Eq, PartialEq)]
pub(super) enum Goal {
    First,
    All,
    Counts,
}

impl Side {
    #[cfg_attr(verus_only, verus_spec(ret =>
        ensures
            ret == Self::Left <==> self == Self::Left && other == Self::Left,
            ret == Self::Right <==> self == Self::Right && other == Self::Right,
            ret == Self::Older <==> self == Self::Older || other == Self::Older,
            ret == Self::Common <==> self != Self::Older && other != Self::Older &&
                (self == Self::Common || other == Self::Common || self != other),
    ))]
    #[inline]
    pub(super) fn joined(self, other: Self) -> Self {
        // Compare discriminants directly: Verus cannot unfold derived equality here.
        if self as u8 == other as u8 {
            self
        } else if matches!(self, Self::Older) || matches!(other, Self::Older) {
            Self::Older
        } else {
            Self::Common
        }
    }

    /// Whether to record this commit, and what to propagate if the walk continues.
    #[cfg_attr(verus_only, verus_spec(ret =>
        ensures
            ret.0 == (self == Self::Common),
            ret.1 is None <==> self == Self::Common && goal == Goal::First && generation < ceiling,
            ret.1 is Some ==> ret.1->Some_0 == if self == Self::Common { Self::Older } else { self },
    ))]
    #[inline]
    pub(super) fn parents(self, goal: Goal, generation: u64, ceiling: u64) -> (bool, Option<Self>) {
        if matches!(self, Self::Common) {
            let done = matches!(goal, Goal::First) && generation < ceiling;
            (true, (!done).then_some(Self::Older))
        } else {
            (false, Some(self))
        }
    }
}

impl Goal {
    /// Inspect pending counts before removing the head. Only below the ceiling
    /// is every unvisited parent behind its child.
    #[cfg_attr(verus_only, verus_spec(ret =>
        ensures ret == (common == 0 && if generation < ceiling {
            if self == Self::Counts { left == 0 && right == 0 } else { left == 0 || right == 0 }
        } else {
            self != Self::Counts && left == 0 && right == 0 && live <= 1
        }),
    ))]
    #[inline]
    pub(super) fn stop(
        self,
        generation: u64,
        ceiling: u64,
        left: usize,
        right: usize,
        common: usize,
        live: usize,
    ) -> bool {
        if common == 0 {
            if left == 0 && right == 0 {
                // With skewed dates stale paint can still eliminate candidates or change counts.
                if generation < ceiling || (!matches!(self, Self::Counts) && live <= 1) {
                    return true;
                }
            } else if !matches!(self, Self::Counts) && generation < ceiling && (left == 0 || right == 0) {
                return true;
            }
        }
        false
    }
}
