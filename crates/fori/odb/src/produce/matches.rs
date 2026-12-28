// Index aligned eight-byte seeds. Verify each proposed copy against the
// original bytes, extending back into the pending literal when possible.
#[derive(Default)]
pub(super) struct Seeds(Vec<u32>);

fn slot(bytes: &[u8], mask: usize) -> Option<usize> {
    let word = u64::from_le_bytes(*bytes.first_chunk()?);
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
        for (i, block) in source.as_chunks::<8>().0.iter().enumerate().rev() {
            if let Some(entry) = slot(block, capacity - 1).and_then(|at| self.0.get_mut(at)) {
                *entry = (i * 8) as u32;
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
            if out.len().saturating_add(at - pending) >= limit {
                return false;
            }
            let Some(index) = slot(tail, self.0.len() - 1) else { break };
            let mut start = self.0[index] as usize;
            let Some(base) = source.get(start..) else {
                at += 1;
                continue;
            };
            let same = base.iter().zip(tail).take_while(|(a, b)| a == b).count();
            if same < 8 {
                at += 1;
                continue;
            }
            let end = at + same;
            while at > pending && start > 0 && source[start - 1] == target[at - 1] {
                start -= 1;
                at -= 1;
            }
            literals(&target[pending..at], out);
            copy(start, end - at, out);
            at = end;
            pending = at;
        }
        literals(&target[pending..], out);
        out.len() < limit
    }
}

#[cfg(test)]
mod tests {
    use super::*;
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
