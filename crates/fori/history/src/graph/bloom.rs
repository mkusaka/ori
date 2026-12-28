use super::word;

#[derive(Clone, Copy)]
pub struct Filter<'a> {
    bits: &'a [u8],
    hashes: u32,
    version: u32,
}

impl<'a> Filter<'a> {
    pub(super) fn at(index: &[u8], data: &'a [u8], i: usize) -> Option<Self> {
        let version = word(data, 0)?;
        let hashes = word(data, 1)?;
        if !matches!(version, 1 | 2) || !(1..=64).contains(&hashes) {
            return None;
        }
        let start = if i == 0 { 0 } else { word(index, i - 1)? as usize };
        let end = word(index, i)? as usize;
        let bits = data.get(12..)?.get(start..end)?;
        if bits.is_empty() {
            return None;
        }
        Some(Self { bits, hashes, version })
    }

    pub fn version(self) -> u32 {
        self.version
    }

    /// Only a negative answer is conclusive, and only against the first parent.
    pub fn maybe_changed(self, path: &[u8]) -> bool {
        let Some(width) = self.bits.len().checked_mul(8) else { return true };
        let a = murmur(self.version, 0x293ae76f, path);
        let b = murmur(self.version, 0x7e646e2c, path);
        (0..self.hashes).all(|i| {
            let bit = a.wrapping_add(i.wrapping_mul(b)) as usize % width;
            self.bits.get(bit / 8).is_none_or(|byte| byte & (1 << (bit % 8)) != 0)
        })
    }
}

// Murmur3 constants and v1 signed-byte rules from Git bloom.c.
fn murmur(version: u32, mut seed: u32, path: &[u8]) -> u32 {
    let extend = |byte: u8| if version == 1 { byte as i8 as u32 } else { u32::from(byte) };
    let mix = |k: u32| k.wrapping_mul(0xcc9e2d51).rotate_left(15).wrapping_mul(0x1b873593);
    let (blocks, tail) = path.as_chunks::<4>();
    for &[a, b, c, d] in blocks {
        let k = extend(a) | (extend(b) << 8) | (extend(c) << 16) | (extend(d) << 24);
        seed = (seed ^ mix(k)).rotate_left(13).wrapping_mul(5).wrapping_add(0xe6546b64);
    }
    let k = tail.iter().rev().fold(0u32, |n, &b| (n << 8) ^ extend(b));
    seed ^= mix(k) ^ path.len() as u32;
    seed = (seed ^ (seed >> 16)).wrapping_mul(0x85ebca6b);
    seed = (seed ^ (seed >> 13)).wrapping_mul(0xc2b2ae35);
    seed ^ (seed >> 16)
}
