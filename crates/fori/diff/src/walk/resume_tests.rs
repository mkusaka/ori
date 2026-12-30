use super::*;
use crate::{Item, append_entry};
use fori_core::{Sha1, Sha256};

fn id<H: HashKind>(byte: u8) -> Id<H> {
    let mut bytes = H::Bytes::default();
    bytes.as_mut().fill(byte);
    Id::from_bytes(bytes.as_ref()).expect("hash width")
}

fn add<H: HashKind>(out: &mut Vec<u8>, name: &[u8], mode: u32, byte: u8) -> Result<()> {
    append_entry(out, TreeEntry { name, item: Item { mode, id: id::<H>(byte) } })
}

struct Tail<const DISPLAY: bool>(&'static [u8]);

impl<const DISPLAY: bool> ReadTrees<Sha1> for Tail<DISPLAY> {
    const DISPLAY_DUPLICATES: bool = DISPLAY;

    fn read_tree(&self, tree: Id<Sha1>, out: &mut Vec<u8>) -> Result<()> {
        if tree == id(1) {
            add::<Sha1>(out, b"a", DIRECTORY, 2)?;
            add::<Sha1>(out, b"c", 0o120000, 0)?;
            if self.0.is_empty() {
                out.extend_from_slice(b"100644 truncated");
            } else {
                add::<Sha1>(out, self.0, 0o100644, b' ')?;
            }
        } else {
            add::<Sha1>(out, b"file", 0o100644, 3)?;
        }
        Ok(())
    }
}

#[test]
fn resumed_heads_guard_the_next_record_before_emission() -> Result<()> {
    for name in [b"b".as_slice(), b"c", b""] {
        let mut seen = Vec::new();
        let result = tree_to_tree(&Tail::<false>(name), None, Some(id(1)), |change| {
            seen.push(change.path.to_vec());
            Ok(())
        });
        assert!(result.is_err());
        assert_eq!(seen, [b"a/file"]);
    }
    let mut seen = Vec::new();
    tree_to_tree(&Tail::<true>(b"c"), None, Some(id(1)), |change| {
        seen.push((change.path.to_vec(), change.after));
        Ok(())
    })?;
    assert_eq!(
        seen,
        [
            (b"a/file".to_vec(), Some(Item { mode: 0o100644, id: id(3) })),
            (b"c".to_vec(), Some(Item { mode: 0o120000, id: id(0) })),
            (b"c".to_vec(), Some(Item { mode: 0o100644, id: id(b' ') })),
        ]
    );
    Ok(())
}

#[test]
fn paired_descent_restores_both_heads_and_keeps_pruned_directories() -> Result<()> {
    struct Pair;
    impl ReadTrees<Sha256> for Pair {
        fn read_tree(&self, tree: Id<Sha256>, out: &mut Vec<u8>) -> Result<()> {
            if tree == id(1) || tree == id(2) {
                let n = if tree == id(1) { 3 } else { 4 };
                add::<Sha256>(out, b"a", DIRECTORY, n)?;
                add::<Sha256>(out, b"b", DIRECTORY, n + 2)?;
                add::<Sha256>(out, b"c", 0o160000, n)?;
            } else if tree == id(3) || tree == id(4) {
                add::<Sha256>(out, b"child", 0o100644, if tree == id(3) { 1 } else { 2 })?;
            } else {
                return Err(bad());
            }
            Ok(())
        }
    }
    let mut seen = Vec::new();
    tree_to_tree_bounded(
        &Pair,
        Some(id(1)),
        Some(id(2)),
        1,
        |path| path == b"a",
        |change| {
            let before = change.before.ok_or_else(bad)?;
            let after = change.after.ok_or_else(bad)?;
            assert_eq!(before.mode, after.mode);
            seen.push((change.path.to_vec(), before.mode, before.id, after.id));
            Ok(())
        },
    )?;
    assert_eq!(
        seen,
        [
            (b"a/child".to_vec(), 0o100644, id(1), id(2)),
            (b"b".to_vec(), DIRECTORY, id(5), id(6)),
            (b"c".to_vec(), 0o160000, id(3), id(4)),
        ]
    );
    Ok(())
}

struct Siblings;
impl<H: HashKind> ReadTrees<H> for Siblings {
    fn read_tree(&self, tree: Id<H>, out: &mut Vec<u8>) -> Result<()> {
        if tree == id(1) {
            for i in 0..64 {
                add::<H>(out, format!("dir{i:02}").as_bytes(), DIRECTORY, 3)?;
            }
        } else if tree == id(2) {
            // A long historical mode and a name containing spaces must not
            // be scanned anew for every directory on the other side.
            out.extend_from_slice(b"0000000100764 z tail \xff");
            out.extend_from_slice(&[b'x'; 1024]);
            out.push(0);
            out.extend_from_slice(id::<H>(b'/').as_bytes());
        } else if tree == id(3) {
            add::<H>(out, b"file", 0o100644, 4)?;
        } else {
            return Err(bad());
        }
        Ok(())
    }
}

#[test]
fn suspended_siblings_parse_each_record_once_in_both_directions() -> Result<()> {
    fn check<H: HashKind>() -> Result<()> {
        for reverse in [false, true] {
            let (old, new) = if reverse { (2, 1) } else { (1, 2) };
            let mut seen = 0;
            PARSES.set(0);
            tree_to_tree(&Siblings, Some(id::<H>(old)), Some(id(new)), |change| {
                let (deleted, added) =
                    if reverse { (change.after, change.before) } else { (change.before, change.after) };
                if seen < 64 {
                    assert_eq!(change.path, format!("dir{seen:02}/file").as_bytes());
                    assert_eq!(deleted, Some(Item { mode: 0o100644, id: id(4) }));
                    assert_eq!(added, None);
                } else {
                    assert_eq!(change.path, [b"z tail \xff".as_slice(), &[b'x'; 1024]].concat());
                    assert_eq!(added, Some(Item { mode: 0o100755, id: id(b'/') }));
                    assert_eq!(deleted, None);
                }
                seen += 1;
                Ok(())
            })?;
            assert_eq!(seen, 65);
            eprintln!("{} reverse={reverse}: 129 records, {} parses", H::FORMAT.name(), PARSES.get());
            assert_eq!(PARSES.get(), 129);
        }
        Ok(())
    }
    check::<Sha1>()?;
    check::<Sha256>()
}
