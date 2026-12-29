// Sample one word per block of the base, then slide over the target.
// The match must cover more than the seed to pay for a copy instruction.
const WINDOW: usize = 8;
const MIN_COPY: usize = 16;
#[derive(Default)]
pub(super) struct Seeds(Vec<u32>);

fn slot(bytes: &[u8; WINDOW], mask: usize) -> usize {
    (u64::from_le_bytes(*bytes).wrapping_mul(0x9e37_79b9_7f4a_7c15) >> 32) as usize & mask
}

fn common(mut a: &[u8], mut b: &[u8]) -> usize {
    let length = a.len();
    while let (Some((x, left)), Some((y, right))) = (a.split_first_chunk::<8>(), b.split_first_chunk::<8>()) {
        let diff = u64::from_le_bytes(*x) ^ u64::from_le_bytes(*y);
        if diff != 0 {
            return length - a.len() + diff.trailing_zeros() as usize / 8;
        }
        a = left;
        b = right;
    }
    length - a.len() + a.iter().zip(b).take_while(|(x, y)| x == y).count()
}
fn varint(mut n: usize, out: &mut Vec<u8>) {
    while n >= 128 {
        out.push(n as u8 | 128);
        n >>= 7;
    }
    out.push(n as u8);
}
fn literals(bytes: &[u8], out: &mut Vec<u8>) {
    for part in bytes.chunks(127) {
        out.push(part.len() as u8);
        out.extend_from_slice(part);
    }
}
fn copy(mut offset: usize, mut count: usize, out: &mut Vec<u8>) {
    while count > 0 {
        let n = count.min(65536);
        let at = out.len();
        out.push(128);
        let mut mask = 128;
        for (i, b) in (offset as u32).to_le_bytes().into_iter().chain((n as u16).to_le_bytes()).enumerate() {
            if b != 0 {
                mask |= 1 << i;
                out.push(b);
            }
        }
        out[at] = mask;
        offset += n;
        count -= n;
    }
}
impl Seeds {
    pub(super) fn bytes(&self) -> usize {
        self.0.capacity() * std::mem::size_of::<u32>()
    }
    fn build(&mut self, source: &[u8]) {
        if !self.0.is_empty() {
            return;
        }
        let capacity = (source.len() / 4).clamp(16, 1 << 20).next_power_of_two();
        self.0.resize(capacity, 0);
        let Some((_, tail)) = source.split_first() else { return };
        // A single extra match on a short tree can turn an otherwise
        // self-contained pack into a thin one. Keep Git's 16-byte spacing
        // and initial literal budget for these small objects.
        let stride = if source.len() < 256 { 2 } else { 1 };
        for (i, block) in tail.as_chunks::<WINDOW>().0.iter().enumerate().step_by(stride).rev() {
            if let Some(entry) = self.0.get_mut(slot(block, capacity - 1)) {
                *entry = (i * WINDOW + 1) as u32;
            }
        }
    }
    pub(super) fn delta(&mut self, source: &[u8], target: &[u8], out: &mut Vec<u8>, limit: usize) -> bool {
        if source.len() > u32::MAX as usize {
            return false;
        }
        self.build(source);
        out.clear();
        varint(source.len(), out);
        varint(target.len(), out);
        let mut pending = 0;
        loop {
            let Some(budget) = limit.checked_sub(out.len()) else { return false };
            // Each 127 literal bytes cost one opcode. A copy can extend
            // backwards, including over the first tentative literal.
            let literal_room = budget - budget.div_ceil(128);
            let probes = if source.len() < 256 {
                literal_room.saturating_sub(MIN_COPY - 2).max(2)
            } else {
                literal_room.saturating_add(WINDOW)
            };
            let Some(tail) = target.get(pending..) else { return false };
            let mut found = None;
            for (skip, key) in tail.array_windows::<WINDOW>().take(probes).enumerate() {
                let Some(&offset) = self.0.get(slot(key, self.0.len() - 1)) else { return false };
                if offset == 0 {
                    continue;
                }
                let Some(base) = source.get(offset as usize..) else { return false };
                let Some(rest) = tail.get(skip..) else { return false };
                let same = common(base, rest);
                if same >= MIN_COPY {
                    found = Some((offset as usize, pending + skip, same));
                    break;
                }
            }
            let Some((mut start, mut at, same)) = found else {
                if tail.len() > literal_room {
                    return false;
                }
                literals(tail, out);
                return true;
            };
            let end = at + same;
            let Some(prefix) = source.get(..start) else { return false };
            let Some(literal) = target.get(pending..at) else { return false };
            let back = prefix.iter().rev().zip(literal.iter().rev()).take_while(|(a, b)| a == b).count();
            start -= back;
            at -= back;
            let Some(bytes) = target.get(pending..at) else { return false };
            literals(bytes, out);
            copy(start, end - at, out);
            pending = end;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn first_match_absorbs_initial_literal() -> fori_core::Result<()> {
        let sequence = |end| (1..=end).map(|n| format!("{n}\n")).collect::<String>().into_bytes();
        let (base, target) = (sequence(64), sequence(32));
        let mut delta = Vec::new();
        assert!(Seeds::default().delta(&base, &target, &mut delta, target.len() / 2 - 32));
        let mut actual = Vec::new();
        crate::delta::apply(&base, &delta, &mut actual)?;
        assert_eq!(actual, target);
        Ok(())
    }
    #[test]
    fn bounded_random_edits_round_trip() -> fori_core::Result<()> {
        let mut state = 0x77ab_53efu32;
        let mut next = || {
            state ^= state << 13;
            state ^= state >> 17;
            state ^= state << 5;
            state as u8
        };
        let mut delta = Vec::new();
        let mut actual = Vec::new();
        for n in [0, 1, 7, 8, 16, 17, 49, 50, 126, 127, 128, 255, 256, 257, 16384, 65535, 65536, 65537] {
            for repeated in [false, true] {
                let base: Vec<_> = (0..n).map(|_| if repeated { 0 } else { next() }).collect();
                let mut seeds = Seeds::default();
                for prefix in [0, 1, 17, 128] {
                    let mut target = vec![next(); prefix];
                    target.extend_from_slice(&base);
                    if let Some(byte) = target.get_mut(n / 2) {
                        *byte ^= next();
                    }
                    for limit in [0, 1, 11, n / 2, usize::MAX] {
                        let encoded = seeds.delta(&base, &target, &mut delta, limit);
                        assert!(encoded || limit != usize::MAX);
                        if encoded {
                            assert!(delta.len() <= limit);
                            crate::delta::apply(&base, &delta, &mut actual)?;
                            assert_eq!(actual, target);
                        }
                    }
                }
            }
        }
        Ok(())
    }
    #[test]
    fn long_copy_and_unaligned_literal() -> fori_core::Result<()> {
        let base: Vec<_> = (0..=255u8).cycle().take(150000).collect();
        let mut target = vec![42; 183];
        target.extend_from_slice(&base[13..]);
        target.extend_from_slice(b"tail");
        let mut delta = Vec::new();
        assert!(Seeds::default().delta(&base, &target, &mut delta, 512));
        let mut actual = Vec::new();
        crate::delta::apply(&base, &delta, &mut actual)?;
        assert_eq!(actual, target);
        Ok(())
    }
}
