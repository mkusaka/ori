//! On-disk entry flags. Monitor validity comes from a separate bitmap.
#[cfg(verus_only)]
use vstd::prelude::*;

#[cfg_attr(verus_only, verus_verify)]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct Flags {
    pub assume_valid: bool,
    pub skip_worktree: bool,
    pub intent_to_add: bool,
    pub fsmonitor_valid: bool,
}

impl Flags {
    #[cfg_attr(verus_only, verus_spec(ret =>
        requires stage <= 3,
        ensures
            (ret.0 & 0x8000 != 0) == self.assume_valid,
            (ret.0 & 0x4000 != 0) == (ret.1 != 0),
            (ret.0 >> 12) & 3 == stage as u16,
            ret.0 & 4095 == if len < 4095 { len as u16 } else { 4095u16 },
            (ret.1 & 0x4000 != 0) == self.skip_worktree,
            (ret.1 & 0x2000 != 0) == self.intent_to_add,
            ret.1 & 0x9fff == 0,
            (ret.1 != 0) == (self.skip_worktree || self.intent_to_add),
    ))]
    #[inline]
    pub(super) fn encode(self, stage: u8, len: usize) -> (u16, u16) {
        let extra = ((self.skip_worktree as u16) << 14) | ((self.intent_to_add as u16) << 13);
        let name = len.min(4095) as u16;
        let bits = ((self.assume_valid as u16) << 15) | (((extra != 0) as u16) << 14) | ((stage as u16) << 12) | name;
        #[cfg(verus_only)]
        proof! {
            let skip = self.skip_worktree;
            let intent = self.intent_to_add;
            let valid = self.assume_valid;
            assert(name <= 4095);
            assert((extra & 0x4000 != 0) == skip && (extra & 0x2000 != 0) == intent &&
                extra & 0x9fff == 0 && (extra != 0) == (skip || intent)) by (bit_vector)
                requires extra == ((skip as u16) << 14) | ((intent as u16) << 13);
            assert((bits & 0x8000 != 0) == valid && (bits & 0x4000 != 0) == (extra != 0) &&
                (bits >> 12) & 3 == stage as u16 && bits & 4095 == name) by (bit_vector)
                requires stage <= 3, name <= 4095,
                    bits == ((valid as u16) << 15) | (((extra != 0) as u16) << 14) | ((stage as u16) << 12) | name;
        }
        (bits, extra)
    }
}

#[cfg_attr(verus_only, verus_spec(ret =>
        ensures ret.assume_valid == (bits & 0x8000 != 0),
            ret.skip_worktree == (extra & 0x4000 != 0),
            ret.intent_to_add == (extra & 0x2000 != 0),
            ret.fsmonitor_valid == valid,
    ))]
#[inline]
pub(super) fn decode(bits: u16, extra: u16, valid: bool) -> Flags {
    Flags {
        assume_valid: bits & 0x8000 != 0,
        skip_worktree: extra & 0x4000 != 0,
        intent_to_add: extra & 0x2000 != 0,
        fsmonitor_valid: valid,
    }
}

#[cfg_attr(verus_only, verus_spec(ret => ensures ret == (bits & 0x4000 != 0)))]
#[inline]
pub(super) fn extended(bits: u16) -> bool {
    bits & 0x4000 != 0
}

#[cfg_attr(verus_only, verus_spec(ret => ensures ret == (extra & 0x9fff == 0)))]
#[inline]
pub(super) fn supported(extra: u16) -> bool {
    #[cfg(verus_only)]
    proof! { assert(!0x6000u16 == 0x9fff) by (bit_vector); }
    extra & !0x6000 == 0
}

#[cfg_attr(verus_only, verus_spec(ret => ensures ret == (bits & 4095) as usize))]
#[inline]
pub(super) fn expected(bits: u16) -> usize {
    (bits & 4095) as usize
}
