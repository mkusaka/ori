use super::{BloomPath, Filter, PAIRS};

#[test]
fn two_byte_filter_uses_the_same_wrapping_bits() {
    for bits in 0..=u16::MAX {
        let bytes = bits.to_le_bytes();
        let filter = Filter { bits: &bytes, hashes: 7, version: 2 };
        let a = u32::MAX - u32::from(bits & 15);
        let b = (u32::from(bits) >> 5) | 1;
        let expected = (0..7u32).all(|i| {
            let bit = (a.wrapping_add(i * b) % 16) as usize;
            bytes[bit / 8] & (1 << (bit % 8)) != 0
        });
        assert_eq!(filter.contains((a, b)), expected);
    }
}

#[test]
fn repeated_path_probes_hash_each_component_once() {
    let path = b"src/lib/file";
    let mut fixed = BloomPath::new(path.to_vec());
    PAIRS.set(0);
    for i in 0..129 {
        let filter = Filter { bits: &[255; 3], hashes: i % 64 + 1, version: 1 + i % 2 };
        assert!(filter.maybe_changed_path(path, Some(&mut fixed)));
    }
    eprintln!("129 positive probes: {} hash pairs", PAIRS.get());
    assert_eq!(PAIRS.get(), 3);
    assert_eq!(fixed.directories.len(), 2);
}

#[test]
fn negative_leaves_do_not_allocate_prefixes_or_hash_unreached_directories() {
    let path = b"a/".repeat(40);
    let mut fixed = BloomPath::new(path.clone());
    let negative = Filter { bits: &[0], hashes: 7, version: 2 };
    PAIRS.set(0);
    for _ in 0..129 {
        assert!(!negative.maybe_changed_path(&path, Some(&mut fixed)));
    }
    assert_eq!(fixed.directories.capacity(), 0);
    assert_eq!(PAIRS.get(), 1);
    let positive = Filter { bits: &[255], ..negative };
    assert!(positive.maybe_changed_path(&path, Some(&mut fixed)));
    assert_eq!(fixed.directories.len(), 32);
    assert_eq!(PAIRS.get(), 33);
    assert!(positive.maybe_changed_path(&path, Some(&mut fixed)));
    assert_eq!(PAIRS.get(), 33);
}

#[test]
fn prefix_cache_extends_only_as_far_as_the_current_filter_allows() {
    let path = b"src/lib/file";
    let mut fixed = BloomPath::new(path.to_vec());
    let mut bits = [0u8; 32];
    let mark = |bits: &mut [u8], name| {
        let bit = super::hashes(name, 2).0 as usize % (bits.len() * 8);
        *bits.get_mut(bit / 8).expect("bit in range") |= 1 << (bit % 8);
    };
    for (component, stored, expected) in [(path.as_slice(), 1, false), (b"src", 2, false), (b"src/lib", 2, true)] {
        mark(&mut bits, component);
        let filter = Filter { bits: &bits, hashes: 1, version: 2 };
        assert_eq!(filter.maybe_changed_path(path, Some(&mut fixed)), expected);
        assert_eq!(fixed.directories.len(), stored);
    }
}

#[test]
fn signed_char_ambiguity_never_uses_a_cached_unsigned_negative() {
    let path = b"ascii/\xff/name";
    let mut fixed = BloomPath::new(path.to_vec());
    let old = Filter { bits: &[0], hashes: 7, version: 1 };
    let new = Filter { version: 2, ..old };
    PAIRS.set(0);
    assert!(old.maybe_changed_path(path, Some(&mut fixed)));
    assert_eq!(PAIRS.get(), 0);
    assert!(!new.maybe_changed_path(path, Some(&mut fixed)));
    assert!(old.maybe_changed_path(path, Some(&mut fixed)));
    assert_eq!(PAIRS.get(), 1);
}

// Reference the original leaf-first walk, including the limit on separators,
// without using the new key storage or prefix iterator.
fn reference(filter: Filter<'_>, path: &[u8]) -> bool {
    if filter.version() == 1 && !path.is_ascii() {
        return true;
    }
    filter.maybe_changed(path)
        && path
            .iter()
            .enumerate()
            .filter(|(_, byte)| **byte == b'/')
            .take(32)
            .all(|(end, _)| path.get(..end).is_none_or(|dir| dir.is_empty() || filter.maybe_changed(dir)))
}

#[test]
fn changed_paths_and_layer_settings_do_not_reuse_the_wrong_bits() {
    let paths = [b"file".as_slice(), b"a/file", b"a/other", b"aa/b/c/d", b"aa/b/c/\xff", b"/x//y"];
    for literal in paths {
        let mut fixed = BloomPath::new(literal.to_vec());
        for byte in 0..=255u8 {
            let data = [byte, byte.reverse_bits(), 0x5a, 0xd7, 0x33];
            for len in [1, 2, 5] {
                let bits = data.get(..len).expect("test width");
                for path in paths {
                    let filter = Filter { bits, hashes: 1 + u32::from(byte % 64), version: 1 + u32::from(byte % 2) };
                    let expected = reference(filter, path);
                    assert_eq!(filter.maybe_changed_path(path, None), expected);
                    assert_eq!(filter.maybe_changed_path(path, Some(&mut fixed)), expected);
                }
            }
        }
    }
}
