use super::{BloomWrite, Paths};
use fori_core::{Error, Id, Result, Sha1};
use fori_diff::{DIRECTORY, Item, ReadTrees, TreeEntry, append_entry};
use std::collections::{BTreeSet, HashMap};

thread_local! {
    pub(super) static SORTED: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

fn id(n: u8) -> Id<Sha1> {
    Id::from_bytes(&[n; 20]).expect("object name")
}

#[derive(Default)]
struct Trees(HashMap<Id<Sha1>, Vec<u8>>);

impl Trees {
    fn add(&mut self, tree: u8, name: &[u8], child: Option<u8>) -> Result<()> {
        let mode = if child.is_some() { DIRECTORY } else { 0o100644 };
        let item = Item { mode, id: id(child.unwrap_or(99)) };
        append_entry(self.0.entry(id(tree)).or_default(), TreeEntry { name, item })
    }
}

impl ReadTrees<Sha1> for Trees {
    fn read_tree(&self, tree: Id<Sha1>, out: &mut Vec<u8>) -> Result<()> {
        out.extend_from_slice(self.0.get(&tree).ok_or_else(|| Error::corrupt("missing tree"))?);
        Ok(())
    }
}

// Include every directory, even if it also occurs as a deleted file.
fn reference(names: &[Vec<u8>], settings: &BloomWrite<'_, Sha1>) -> Vec<u8> {
    let mut keys = BTreeSet::new();
    for path in names {
        keys.insert(path.as_slice());
        for (i, &byte) in path.iter().enumerate() {
            if byte == b'/' {
                keys.insert(&path[..i]);
            }
        }
    }
    if keys.len() > settings.max_paths {
        return vec![0xff];
    }
    let size = (keys.len() * settings.bits as usize).div_ceil(8).max(1);
    let mut bits = vec![0; size];
    for key in keys {
        let (mut hash, step) = super::super::bloom::hashes(key, settings.version);
        for _ in 0..settings.hashes {
            let bit = hash as usize % (size * 8);
            bits[bit / 8] |= 1 << (bit % 8);
            hash = hash.wrapping_add(step);
        }
    }
    bits
}

#[test]
fn file_directory_transitions_count_each_prefix_once_in_either_direction() -> Result<()> {
    let mut paths = Paths::default();
    for mask in 0..8 {
        let mut trees = Trees::default();
        let mut names = Vec::new();
        for (i, &name) in b"abc".iter().enumerate() {
            trees.add(1, &[name], None)?;
            names.push(vec![name]);
            // Punctuation sorts between a file and the directory of that
            // name, so the duplicate prefix need not be adjacent.
            if mask & (1 << i) != 0 {
                trees.add(1, &[name, b'.'], None)?;
                names.push(vec![name, b'.']);
            }
            let sub = i as u8 + 3;
            trees.add(2, &[name], Some(sub))?;
            trees.add(sub, b"sub", Some(6))?;
            names.push(vec![name, b'/', b's', b'u', b'b', b'/', 0xff]);
        }
        trees.add(6, &[0xff], None)?;
        for (old, new) in [(1, 2), (2, 1)] {
            for version in [1, 2] {
                for limit in 0..=14 {
                    let settings = BloomWrite { max_paths: limit, ..BloomWrite::new(version) };
                    let mut data = vec![42];
                    SORTED.set(0);
                    let upgraded = paths.append(&trees, Some(id(old)), id(new), &settings, &mut data, Some(&[77]))?;
                    assert!(!upgraded);
                    let expected = reference(&names, &settings);
                    assert_eq!(data, [vec![42], expected].concat(), "{mask} {old} {version} {limit}");
                    if limit == 14 {
                        assert_eq!(SORTED.get() == 0, mask == 0);
                    }
                }
            }
        }
    }
    Ok(())
}

#[test]
fn ascii_upgrades_and_errors_do_not_leak_between_commits() -> Result<()> {
    let mut trees = Trees::default();
    trees.add(1, b"dir", Some(2))?;
    let mut paths = Paths::default();
    let settings = BloomWrite::new(2);
    let mut data = vec![42];
    assert!(paths.append(&trees, None, id(1), &settings, &mut data, Some(&[77])).is_err());
    assert_eq!(data, [42]);
    trees.add(2, b"leaf", None)?;
    assert!(paths.append(&trees, Some(id(1)), id(2), &settings, &mut data, Some(&[77]))?);
    assert_eq!(data, [42, 77]);
    assert!(!paths.append(&trees, Some(id(1)), id(1), &settings, &mut data, None)?);
    assert_eq!(data, [42, 77, 0]);
    assert!(paths.ranges.is_empty());
    Ok(())
}

#[test]
fn ordered_changes_need_no_sort_at_or_above_the_budget() -> Result<()> {
    let mut trees = Trees::default();
    trees.add(1, b"src", Some(2))?;
    trees.add(2, b"sub", Some(3))?;
    let mut names = Vec::new();
    for i in 0..127 {
        let file = format!("file-{i:03}");
        trees.add(3, file.as_bytes(), None)?;
        names.push(format!("src/sub/{file}").into_bytes());
    }
    let mut paths = Paths::default();
    for limit in [129, 128, 0, 512] {
        let settings = BloomWrite { max_paths: limit, ..BloomWrite::new(2) };
        let mut bits = Vec::new();
        SORTED.set(0);
        assert!(!paths.append(&trees, None, id(1), &settings, &mut bits, None)?);
        assert_eq!(bits, reference(&names, &settings));
        eprintln!("129 distinct keys, budget {limit}: {} ranges sorted", SORTED.get());
        assert_eq!(SORTED.get(), 0);
    }
    Ok(())
}
