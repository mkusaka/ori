use super::*;
use crate::Overrides;
use fori_core::{ObjectKind, Sha1, Sha256, hash_object};
use fori_odb::ObjectStore;

#[test]
fn one_path_needs_only_literal_bytes_before_the_first_tree() -> Result<()> {
    for path in [b"bench-history".as_slice(), b"dir/dir/file"] {
        let trie = Trie::<Sha1>::compile(&[path.to_vec()])?;
        let Trie::Literal { path: compiled, items } = trie else { panic!("expected a single route") };
        let bytes = compiled.len();
        eprintln!("{} literal bytes: {bytes} compiled bytes", path.len());
        assert_eq!(bytes, path.len());
        assert_eq!(compiled, path);
        assert_eq!(items.capacity(), 0);
    }
    Ok(())
}

#[test]
fn literals_and_shared_routes_require_the_same_components() -> Result<()> {
    for path in [b"/a".as_slice(), b"a/", b"a//b", b".", b"..", b"a/./b", b"a/../b", b"a\0b", b"a/b\0"] {
        for routes in [vec![path.to_vec()], vec![b"a".to_vec(), path.to_vec()]] {
            let Err(err) = Trie::<Sha1>::compile(&routes) else { panic!("accepted {path:?}") };
            assert!(err.to_string().contains("expected a literal repository path"));
        }
    }
    for path in [b"".as_slice(), b"...", b".x/.../x", b"a/\xff", b"a/a/a"] {
        Trie::<Sha1>::compile(&[path.to_vec()])?;
        Trie::<Sha1>::compile(&[path.to_vec(), path.to_vec()])?;
    }
    Ok(())
}

#[test]
fn missing_items_are_cached_but_read_failures_are_not() -> Result<()> {
    fn check<H: HashKind>() -> Result<()> {
        let store = ObjectStore::<H>::standalone()?;
        let mut history = History::new(&store, Overrides::default());
        let mut trie = Trie::compile(&[b"dir/file".to_vec()])?;
        let empty = hash_object(ObjectKind::Tree, b"")?;
        assert!(trie.item(&mut history, empty, 1).is_err());
        assert_eq!(history.object_reads(), 0);
        for _ in 0..3 {
            assert_eq!(trie.item(&mut history, empty, 0)?, None);
        }
        assert_eq!(history.object_reads(), 1);
        for _ in 0..2 {
            assert!(trie.item(&mut history, Id::null(), 0).is_err());
        }
        assert_eq!(history.object_reads(), 3);
        let Trie::Literal { items, .. } = trie else { panic!("expected a single route") };
        assert_eq!(items.len(), 1);
        assert_eq!(items.get(&(empty, 0)), Some(&None));
        Ok(())
    }
    check::<Sha1>()?;
    check::<Sha256>()
}
