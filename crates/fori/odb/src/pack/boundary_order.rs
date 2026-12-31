//! Order deferred blob probes by pack position, not by object name.

// Keep the two histograms together within 32 KiB. Narrow the distances,
// never the pack offsets: a small interval can be anywhere in a large pack.
const MAX_BITS: u32 = 13;
const MIN_ROWS: usize = 1 << MAX_BITS;

pub(super) fn unique(offsets: &mut Vec<u64>) {
    // A LIFO tree walk can produce a complete pack run in reverse.
    if offsets.len() >= MIN_ROWS && offsets.is_sorted_by(|a, b| a >= b) {
        offsets.reverse();
    } else if !radix(offsets) {
        offsets.sort_unstable();
    }
    offsets.dedup();
}

// Return false without changing any row if comparison sorting is preferable
// or the temporary storage isn't available. Both paths retain invalid offsets
// for the ordinary bounds checks before reading any header.
fn radix(offsets: &mut [u64]) -> bool {
    if !(MIN_ROWS..=usize::from(u16::MAX)).contains(&offsets.len()) || offsets.is_sorted() {
        return false;
    }
    let (min, max) = offsets.iter().fold((u64::MAX, 0), |(lo, hi), &pos| (lo.min(pos), hi.max(pos)));
    let bits = (u64::BITS - (max - min).leading_zeros()).div_ceil(2);
    if bits > MAX_BITS {
        return false;
    }
    let buckets = 1usize << bits;
    let mask = buckets - 1;
    let mut counts = Vec::new();
    let mut scratch = Vec::new();
    if counts.try_reserve_exact(2 * buckets).is_err() || scratch.try_reserve_exact(offsets.len()).is_err() {
        return false;
    }
    counts.resize(2 * buckets, 0u16);
    scratch.resize(offsets.len(), 0u32);
    let (low, high) = counts.split_at_mut(buckets);
    // Each histogram sums to the original batch length, including repeats.
    for &pos in offsets.iter() {
        let distance = (pos - min) as usize;
        low[distance & mask] += 1;
        high[distance >> bits] += 1;
    }
    for histogram in [&mut *low, &mut *high] {
        let mut start = 0;
        for count in histogram {
            let len = *count;
            *count = start;
            start += len;
        }
    }
    for &pos in offsets.iter() {
        let distance = (pos - min) as u32;
        let slot = &mut low[distance as usize & mask];
        scratch[usize::from(*slot)] = distance;
        *slot += 1;
    }
    // A forward scatter preserves low-digit order inside each high bucket.
    for distance in scratch {
        let slot = &mut high[(distance >> bits) as usize];
        offsets[usize::from(*slot)] = min + u64::from(distance);
        *slot += 1;
    }
    true
}

#[cfg(test)]
mod tests;
