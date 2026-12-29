// Git's delta search consumes a 16-byte window before testing for a
// copy. A match can then extend back into the pending literal.
const WINDOW: usize = 16;
#[derive(Default)]
pub(super) struct Seeds(Vec<u32>);

fn slot(bytes: &[u8], mask: usize) -> Option<usize> {
    let (a, rest) = bytes.split_first_chunk::<8>()?;
    let word = u64::from_le_bytes(*a) ^ u64::from_le_bytes(*rest.first_chunk()?).rotate_left(19);
    Some((word.wrapping_mul(0x9e37_79b9_7f4a_7c15) >> 32) as usize & mask)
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
    fn build(&mut self, source: &[u8]) {
        if !self.0.is_empty() {
            return;
        }
        let capacity = (source.len() / 4).clamp(16, 1 << 20).next_power_of_two();
        self.0.resize(capacity, u32::MAX);
        let Some((_, tail)) = source.split_first() else { return };
        for (i, block) in tail.as_chunks::<WINDOW>().0.iter().enumerate().rev() {
            if let Some(entry) = slot(block, capacity - 1).and_then(|at| self.0.get_mut(at)) {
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
        let mut at = 0;
        while let Some(tail) = target.get(at..) {
            if tail.len() < WINDOW + 4 {
                break;
            }
            let literal = at.saturating_sub(pending).saturating_add(WINDOW - 1);
            // The initial 16 bytes are tentative. Git tests the first
            // rolling window (source[1..=16]) before enforcing max_size:
            // a match can absorb the entire leading literal. In SHA-256
            // even the initial window can exceed the budget for a short blob.
            if at > 1 && out.len().saturating_add(literal).saturating_add(literal.div_ceil(127)) > limit {
                return false;
            }
            let Some(index) = slot(tail, self.0.len() - 1) else { break };
            let Some(&offset) = self.0.get(index) else { return false };
            let mut start = offset as usize;
            let Some(base) = source.get(start..) else {
                at += 1;
                continue;
            };
            let same = base.iter().zip(tail).take_while(|(a, b)| a == b).count();
            if same < WINDOW + 4 {
                at += 1;
                continue;
            }
            let end = at + same;
            let Some(prefix) = source.get(..start) else { return false };
            let Some(literal) = target.get(pending..at) else { return false };
            let back = prefix.iter().rev().zip(literal.iter().rev()).take_while(|(a, b)| a == b).count();
            start -= back;
            at -= back;
            let Some(bytes) = target.get(pending..at) else { return false };
            literals(bytes, out);
            copy(start, end - at, out);
            at = end;
            pending = at;
        }
        let Some(bytes) = target.get(pending..) else { return false };
        literals(bytes, out);
        out.len() <= limit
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
