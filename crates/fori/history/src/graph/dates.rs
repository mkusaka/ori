//! CDAT stores a 30-bit level and a 34-bit time. GDA2 offsets count from that stored time.
#[cfg(verus_only)]
use vstd::prelude::*;

#[cfg_attr(verus_only, verus_verify)]
const HIGH: u32 = 0x8000_0000;

#[cfg_attr(verus_only, verus_spec(ret =>
    ensures ret == value % 0x4_0000_0000,
))]
#[inline]
pub(super) fn time(value: u64) -> u64 {
    #[cfg(verus_only)]
    proof! { assert((value & 0x3_ffff_ffffu64) == value % 0x4_0000_0000u64) by (bit_vector); }
    value & 0x3_ffff_ffff
}

#[cfg_attr(verus_only, verus_spec(ret =>
    ensures ret == packed / 0x4_0000_0000,
))]
#[inline]
pub(super) fn level(packed: u64) -> u64 {
    #[cfg(verus_only)]
    proof! { assert((packed >> 34u64) == packed / 0x4_0000_0000u64) by (bit_vector); }
    packed >> 34
}

#[cfg_attr(verus_only, verus_spec(ret =>
    ensures ret % 0x4_0000_0000 == stamp % 0x4_0000_0000,
        ret / 0x4_0000_0000 == depth % 0x4000_0000,
))]
#[inline]
pub(super) fn pack(depth: u32, stamp: u64) -> u64 {
    let low = time(stamp);
    #[cfg(verus_only)]
    proof! {
        assert((((depth as u64) << 34u64) | low) % 0x4_0000_0000u64 == low
            && (((depth as u64) << 34u64) | low) / 0x4_0000_0000u64 == (depth % 0x4000_0000u32) as u64)
            by (bit_vector) requires low < 0x4_0000_0000u64;
    }
    u64::from(depth) << 34 | low
}

#[cfg_attr(verus_only, verus_spec(ret =>
    ensures ret is Some <==> date >= stamp % 0x4_0000_0000,
        ret is Some ==> ret->Some_0 == date - stamp % 0x4_0000_0000,
))]
#[inline]
pub(super) fn offset(stamp: u64, date: u64) -> Option<u64> {
    date.checked_sub(time(stamp))
}

#[cfg_attr(verus_only, verus_spec(ret =>
    ensures ret == (delta >= 0x8000_0000),
))]
#[inline]
pub(super) fn indirect(delta: u64) -> bool {
    delta >= u64::from(HIGH)
}

#[cfg_attr(verus_only, verus_spec(ret =>
    ensures ret is Some <==> remaining / 8 <= total,
        ret is Some && total < 0x8000_0000 ==> ret->Some_0 == 0x8000_0000 + total - remaining / 8,
))]
#[inline]
pub(super) fn pointer(total: usize, remaining: usize) -> Option<u32> {
    let index = total.checked_sub(remaining / 8)?;
    #[cfg_attr(verus_only, verifier::truncate)]
    let word = index as u32;
    #[cfg(verus_only)]
    proof! {
        if total < 0x8000_0000 {
            assert((word | 0x8000_0000u32) == add(word, 0x8000_0000u32)) by (bit_vector)
                requires word < 0x8000_0000u32;
        }
    }
    Some(word | HIGH)
}

#[cfg_attr(verus_only, verus_spec(ret =>
    ensures ret is Some <==> word >= 0x8000_0000,
        ret is Some ==> ret->Some_0 == word - 0x8000_0000,
))]
#[inline]
pub(super) fn index(word: u32) -> Option<usize> {
    #[cfg(verus_only)]
    proof! {
        assert((word & !0x8000_0000u32) == word % 0x8000_0000u32) by (bit_vector);
        if word >= HIGH { assert(word % 0x8000_0000 == word - 0x8000_0000); }
    }
    (word >= HIGH).then_some((word & !HIGH) as usize)
}

#[cfg_attr(verus_only, verus_spec(ret =>
    ensures ret == (word >= 0x8000_0000 && 8 * (word - 0x8000_0000 + 1) > bytes),
))]
#[inline]
pub(super) fn missing(word: u32, bytes: usize) -> bool {
    match index(word) {
        Some(i) => i >= bytes / 8,
        None => false,
    }
}

#[cfg(verus_only)]
verus! {
    pub(super) open spec fn sum(stamp: u64, delta: u64) -> Option<u64> {
        if stamp + delta <= u64::MAX { Some((stamp + delta) as u64) } else { None }
    }
}

#[cfg_attr(verus_only, verus_spec(ret =>
    requires word >= 0x8000_0000 ==> read.requires((((word - 0x8000_0000) as usize),)),
    ensures word < 0x8000_0000 ==> ret == sum(stamp, word as u64),
        word >= 0x8000_0000 ==> exists|v: Option<u64>|
            #[trigger] read.ensures((((word - 0x8000_0000) as usize),), v) &&
            ret == match v { Some(d) => sum(stamp, d), None => None },
))]
#[inline]
pub(super) fn corrected(stamp: u64, word: u32, read: impl FnOnce(usize) -> Option<u64>) -> Option<u64> {
    let delta = match index(word) {
        Some(i) => read(i)?,
        None => u64::from(word),
    };
    stamp.checked_add(delta)
}
