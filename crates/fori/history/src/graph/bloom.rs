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
        // A v1 graph does not record whether its writer used signed or unsigned char.
        if self.version == 1 && !path.is_ascii() {
            return true;
        }
        let Some(width) = self.bits.len().checked_mul(8) else { return true };
        let (a, b) = hashes(path, self.version);
        (0..self.hashes).all(|i| {
            let bit = a.wrapping_add(i.wrapping_mul(b)) as usize % width;
            self.bits.get(bit / 8).is_none_or(|byte| byte & (1 << (bit % 8)) != 0)
        })
    }
}

// Version 1 follows the platform's C char signedness (Git bloom.c).
pub(super) fn hashes(path: &[u8], version: u32) -> (u32, u32) {
    let signed = version == 1 && std::ffi::c_char::MIN != 0 && !path.is_ascii();
    (murmur(0x293ae76f, path, signed), murmur(0x7e646e2c, path, signed))
}

// Murmur3 constants from Git bloom.c.
fn murmur(mut seed: u32, path: &[u8], signed: bool) -> u32 {
    let mix = |k: u32| k.wrapping_mul(0xcc9e2d51).rotate_left(15).wrapping_mul(0x1b873593);
    let (blocks, tail) = path.as_chunks::<4>();
    for &block in blocks {
        let k = if signed {
            block.iter().rev().fold(0u32, |n, &b| (n << 8) | (b as i8 as u32))
        } else {
            u32::from_le_bytes(block)
        };
        seed = (seed ^ mix(k)).rotate_left(13).wrapping_mul(5).wrapping_add(0xe6546b64);
    }
    let k = tail.iter().rev().fold(0u32, |n, &b| (n << 8) ^ if signed { b as i8 as u32 } else { u32::from(b) });
    seed ^= mix(k) ^ path.len() as u32;
    seed = (seed ^ (seed >> 16)).wrapping_mul(0x85ebca6b);
    seed = (seed ^ (seed >> 13)).wrapping_mul(0xc2b2ae35);
    seed ^ (seed >> 16)
}
