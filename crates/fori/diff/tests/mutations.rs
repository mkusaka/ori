#![forbid(unsafe_code)]
use fori_core::{HashKind, ObjectKind, Result, Sha1, Sha256, hash_object};
use fori_diff::{DIRECTORY, TreeIter, append_entry};
use fori_index::{Edit, Entry, Index, WriteOptions};

#[test]
fn tree_order_state_does_not_retain_object_names() {
    assert_eq!(size_of::<TreeIter<'_, Sha1>>(), size_of::<TreeIter<'_, Sha256>>());
}

fn record<H: HashKind>(mode: &[u8], name: &[u8], byte: u8) -> Vec<u8> {
    let mut data = [mode, b" ", name, b"\0"].concat();
    data.resize(data.len() + H::LEN, byte);
    data
}

#[test]
fn canonical_tree_records_round_trip_without_scanning_the_id() -> Result<()> {
    fn check<H: HashKind>() -> Result<()> {
        // Sorted with an implicit slash for the directory. Raw IDs can
        // contain all three delimiters, including at either end.
        let rows: &[(&[u8], &[u8], u8)] = &[
            (b"100644", b" a b", b'/'),
            (b"100755", b"d.txt", b' '),
            (b"40000", b"d", 0),
            (b"120000", b"d0", 0xff),
            (b"160000", b"\xff\n\t", b'/'),
        ];
        let data: Vec<u8> = rows.iter().flat_map(|&(mode, name, byte)| record::<H>(mode, name, byte)).collect();
        let mut entries = TreeIter::<H>::new(&data);
        let mut rebuilt = Vec::new();
        for &(mode, name, byte) in rows {
            let entry = entries.next().transpose()?.ok_or_else(|| fori_core::Error::corrupt("missing row"))?;
            assert_eq!(entry.name, name);
            assert_eq!(entry.item.id.as_bytes(), vec![byte; H::LEN]);
            append_entry(&mut rebuilt, entry)?;
            assert_eq!(entries.remaining(), data.len() - rebuilt.len());
            // Any truncation inside this record fails even if the name
            // is followed by an ID consisting entirely of NULs.
            let one = record::<H>(mode, name, byte);
            for end in 1..one.len() {
                let mut short = TreeIter::<H>::new(&one[..end]);
                assert!(matches!(short.next(), Some(Err(_))));
                assert!(short.next().is_none());
            }
        }
        assert!(entries.next().is_none());
        assert_eq!(rebuilt, data);
        Ok(())
    }
    check::<Sha1>()?;
    check::<Sha256>()
}

#[test]
fn mode_prefixes_never_override_the_full_octal_value() -> Result<()> {
    fn check<H: HashKind>() -> Result<()> {
        let modes: &[(&[u8], u32)] = &[
            (b"040000", DIRECTORY),
            (b"40777", DIRECTORY),
            (b"100600", 0o100644),
            (b"100664", 0o100644),
            (b"100744", 0o100755),
            (b"120777", 0o120000),
            (b"160001", 0o160000),
            (b"000000000000000000000100755", 0o100755),
            (b"100644000", DIRECTORY),
        ];
        for &(digits, expected) in modes {
            let data = record::<H>(digits, b"name with space", b'/');
            let mut entries = TreeIter::<H>::new(&data);
            let item = entries.next().transpose()?;
            assert_eq!(item.map(|e| (e.item.mode, e.name)), Some((expected, b"name with space".as_slice())));
            assert_eq!(entries.remaining(), 0);
        }
        Ok(())
    }
    check::<Sha1>()?;
    check::<Sha256>()
}

#[test]
fn tree_separators_modes_and_reserved_names_still_fail_closed() {
    fn check<H: HashKind>() {
        for digits in [b"".as_slice(), b"0", b"1006448", b"100644\0", b"40000/", b"160000\t", b"40000100644"] {
            let data = record::<H>(digits, b"ok", 0);
            assert!(matches!(TreeIter::<H>::new(&data).next(), Some(Err(_))));
        }
        for digits in [b"100644".as_slice(), b"0100644", b"40000", b"040000"] {
            for name in [b"".as_slice(), b".", b"..", b".Git", b".GIT", b"/", b"/a", b"a/", b"a//b"] {
                let mut data = record::<H>(digits, name, b' ');
                data.extend(record::<H>(b"100644", b"z", 1));
                let mut iter = TreeIter::<H>::new(&data);
                assert!(matches!(iter.next(), Some(Err(_))));
                assert_eq!(iter.remaining(), 0);
                assert!(iter.next().is_none());
            }
        }
        // A NUL before the first space must not steal the next entry's mode.
        let mut data = b"100644\0".to_vec();
        data.extend(record::<H>(b"100644", b"z", 0));
        assert!(matches!(TreeIter::<H>::new(&data).next(), Some(Err(_))));
    }
    check::<Sha1>();
    check::<Sha256>();
}

#[test]
fn tree_writer_still_checks_the_entire_supplied_name() -> Result<()> {
    let data = record::<Sha1>(b"100644", b"a", 1);
    let mut entry = TreeIter::<Sha1>::new(&data).next().transpose()?.ok_or_else(|| fori_core::Error::corrupt("row"))?;
    let mut out = data.clone();
    for name in [b"".as_slice(), b".", b"..", b".gIt", b"a/b", b"a\0b"] {
        entry.name = name;
        assert!(append_entry(&mut out, entry).is_err());
        assert_eq!(out, data);
    }
    Ok(())
}

#[test]
fn tree_order_uses_normalized_mode_and_name_not_previous_id() -> Result<()> {
    fn check<H: HashKind>() -> Result<()> {
        for (mode, second) in [(b"040000".as_slice(), b"d.txt".as_slice()), (b"100644", b"d")] {
            let mut data = record::<H>(mode, b"d", 1);
            data.extend(record::<H>(b"100755", second, 2));
            let mut iter = TreeIter::<H>::new(&data);
            assert!(iter.next().transpose()?.is_some());
            assert!(matches!(iter.next(), Some(Err(_))));
            assert!(iter.next().is_none());
        }
        Ok(())
    }
    check::<Sha1>()?;
    check::<Sha256>()
}

#[test]
fn damaged_records() -> Result<()> {
    let id = hash_object::<Sha1>(ObjectKind::Blob, b"test")?;
    let mut tree = b"100664 a\0".to_vec();
    tree.extend_from_slice(id.as_bytes());
    assert_eq!(TreeIter::<Sha1>::new(&tree).next().transpose()?.map(|e| e.item.mode), Some(0o100644));
    let mut index = Vec::new();
    let opts = WriteOptions { skip_hash: true, ..Default::default() };
    let put = |path: &'static [u8]| {
        Edit::Put(Entry { path, mode: 0o100644, stage: 0, id, flags: Default::default(), stat: Default::default() })
    };
    Index::empty().splice(&[put(b"a"), put(b"b/file")], &opts)?.write(None, &mut index)?;
    let mut seed = 17u32;
    for _ in 0..4096 {
        let mut damage = |input: &[u8]| {
            let mut data = input.to_vec();
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            let pos = seed as usize % data.len();
            if seed & 7 == 0 {
                data.truncate(pos);
            } else if let Some(c) = data.get_mut(pos) {
                *c ^= (seed >> 23) as u8;
            }
            data
        };
        for item in TreeIter::<Sha1>::new(&damage(&tree)) {
            if item.is_err() {
                break;
            }
        }
        if let Ok(parsed) = Index::<Sha1>::parse(damage(&index)) {
            let _ = parsed.cache_tree();
            let _ = parsed.cursor().get(b"a", 0);
            let _ = parsed.splice(&[put(b"a")], &opts).and_then(|p| p.write(None, &mut Vec::new()));
        }
    }
    Ok(())
}
