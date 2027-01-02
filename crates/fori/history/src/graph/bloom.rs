use super::word;

#[derive(Clone, Copy)]
pub struct Filter<'a> {
    bits: &'a [u8],
    hashes: u32,
    version: u32,
}

type Key = (u32, u32);

// Keep keys with the immutable literal. The filter width and number of
// probes belong to the current graph layer, not to the path.
pub(crate) struct BloomPath {
    path: Vec<u8>,
    leaf: Option<Key>,
    directories: Vec<Key>,
}

impl BloomPath {
    pub(crate) fn new(path: Vec<u8>) -> Self {
        Self { path, leaf: None, directories: Vec::new() }
    }
}

impl<'a> Filter<'a> {
    pub(super) fn from_bits(data: &[u8], bits: &'a [u8]) -> Option<Self> {
        let version = word(data, 0)?;
        let hashes = word(data, 1)?;
        if !matches!(version, 1 | 2) || !(1..=64).contains(&hashes) {
            return None;
        }
        if bits.is_empty() {
            return None;
        }
        Some(Self { bits, hashes, version })
    }

    pub(super) fn bytes(self) -> &'a [u8] {
        self.bits
    }

    pub(super) fn hashes(self) -> u32 {
        self.hashes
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
        self.contains(hashes(path, self.version))
    }

    pub(crate) fn maybe_changed_path(self, path: &[u8], fixed: Option<&mut BloomPath>) -> bool {
        // Even ASCII directories cannot disambiguate a v1 non-ASCII leaf.
        if self.version == 1 && !path.is_ascii() {
            return true;
        }
        // ASCII keys agree across versions. Non-ASCII probes here are v2 only.
        let mut fixed = fixed.filter(|p| p.path == path);
        let leaf = match &mut fixed {
            Some(p) => *p.leaf.get_or_insert_with(|| hashes(path, 2)),
            None => hashes(path, 2),
        };
        if !self.contains(leaf) {
            return false;
        }
        // A directory negative can rule out a leaf false positive. Compute
        // only prefixes reached before the first negative, at most 32.
        for (i, end) in memchr::memchr_iter(b'/', path).take(32).filter(|&end| end != 0).enumerate() {
            let key = if let Some(&key) = fixed.as_ref().and_then(|p| p.directories.get(i)) {
                key
            } else {
                let Some(dir) = path.get(..end) else { return true };
                let key = hashes(dir, 2);
                if let Some(p) = &mut fixed {
                    p.directories.push(key);
                }
                key
            };
            if !self.contains(key) {
                return false;
            }
        }
        true
    }

    fn contains(self, (a, b): Key) -> bool {
        // The default filter for a one-path change is two bytes. Test its
        // bits in a register, without dividing or looking up a byte per probe.
        if let Ok(bits) = <[u8; 2]>::try_from(self.bits) {
            let bits = u16::from_le_bytes(bits);
            return (0..self.hashes).all(|i| bits & (1 << (a.wrapping_add(i.wrapping_mul(b)) & 15)) != 0);
        }
        let Some(width) = self.bits.len().checked_mul(8) else { return true };
        (0..self.hashes).all(|i| {
            let bit = a.wrapping_add(i.wrapping_mul(b)) as usize % width;
            self.bits.get(bit / 8).is_none_or(|byte| byte & (1 << (bit % 8)) != 0)
        })
    }
}

#[cfg(test)]
thread_local! {
    static PAIRS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
mod tests;

// Version 1 follows the platform's C char signedness (Git bloom.c).
pub(super) fn hashes(path: &[u8], version: u32) -> (u32, u32) {
    #[cfg(test)]
    PAIRS.set(PAIRS.get() + 1);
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
