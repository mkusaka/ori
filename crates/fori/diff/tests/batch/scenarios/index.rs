use super::*;
use fori_diff::merge::staged_paths;
use fori_index::Image;

fn preflight<H: HashKind>() -> Result<()> {
    let path = std::env::temp_dir().join(format!("fori-index-merge-{}-{}", std::process::id(), H::LEN));
    std::fs::create_dir(&path).map_err(|e| Error::io("create fixture", &path, e))?;
    let repo = Repo(path);
    repo.run(&["init", "-q", &format!("--object-format={}", H::FORMAT.name())], b"")?;
    let mut db = Memory::<H>::default();
    let mut stream = Vec::new();
    let start = edit(Files::new(), "a=#1:10")?;
    let a = materialize(&mut db, &mut stream, &start)?;
    let e = materialize(&mut db, &mut stream, &edit(start.clone(), "a>subdir/a subdir/e")?)?;
    let unrelated = materialize(&mut db, &mut stream, &edit(start.clone(), "random_file=")?)?;
    let related = materialize(&mut db, &mut stream, &edit(start, "subdir/e=")?)?;
    let b = edit(Files::new(), "a=#1:11 b")?;
    let ours = materialize(&mut db, &mut stream, &b)?;
    let mut images = vec![];
    // Git t6424: unrelated add, related deletion and modification, both
    // staged versions of subdir/a, stat-only and explicit head != HEAD.
    for delta in ["random_file=", "-a", "-b", "a=#1:12", "a=#0:10", "subdir/a=#1:10", "subdir/a=#1:11", ""] {
        images.push(materialize(&mut db, &mut stream, &edit(b.clone(), delta)?)?);
    }
    let initial = edit(Files::new(), "a=hello b=hello c=hello d/e=hello")?;
    let c0 = materialize(&mut db, &mut stream, &initial)?;
    let main = edit(initial.clone(), "a=hello:hello d/e=hello:hello")?;
    let c1 = materialize(&mut db, &mut stream, &main)?;
    let c2 = materialize(&mut db, &mut stream, &edit(initial, "a=hello:goodbye")?)?;
    let c = materialize(&mut db, &mut stream, &edit(Files::new(), "a=#1:10 c")?)?;
    repo.run(&["fast-import", "--quiet"], &stream)?;
    repo.run(&["symbolic-ref", "HEAD", "refs/heads/scenarios"], b"")?;
    let image = || -> Result<Image<H>> {
        let path = repo.0.join(".git/index");
        Image::open(std::fs::read(&path).map_err(|e| Error::io("read index", &path, e))?, Default::default(), true)
    };
    // t6424 fast-forward: an unrelated staged file survives, a file
    // blocking the incoming tree stops the update without changing it.
    for (before, success) in [(unrelated, true), (related, false)] {
        repo.run(&["read-tree", before.hex().as_str()], b"")?;
        repo.status(&["read-tree", "-i", "-m", a.hex().as_str(), e.hex().as_str()], b"", success)?;
        let (head, path) = if success { (e, b"random_file".as_slice()) } else { (a, b"subdir/e".as_slice()) };
        assert_eq!(staged_paths(&db, head, &image()?)?, [path]);
    }
    for root in images {
        repo.run(&["read-tree", root.hex().as_str()], b"")?;
        let expected = repo.run(&["diff-index", "--cached", "--name-only", "-z", ours.hex().as_str()], b"")?;
        let changed = staged_paths(&db, ours, &image()?)?;
        assert_eq!(changed, expected.split(|&v| v == 0).filter(|p| !p.is_empty()).collect::<Vec<_>>());
        assert_eq!(changed.is_empty(), root == ours);
        // Check the actual wrapper as well, including its early no-op
        // path (F has the tree of A) and explicit head different from HEAD.
        let incoming = if root == ours {
            a
        } else if changed.iter().any(|p| p == b"subdir/a") {
            e
        } else {
            c
        };
        let check = |other: Id<H>| -> Result<()> {
            let out = repo.status(
                &["merge-recursive", a.hex().as_str(), "--", ours.hex().as_str(), other.hex().as_str()],
                b"",
                changed.is_empty(),
            )?;
            if !changed.is_empty() {
                assert!(
                    String::from_utf8_lossy(&out).contains("would be overwritten by merge"),
                    "{}",
                    String::from_utf8_lossy(&out)
                );
            }
            assert!(staged_paths(&db, root, &image()?)?.is_empty());
            Ok(())
        };
        check(incoming)?;
        if changed.iter().any(|p| p == b"random_file") {
            check(a)?;
        }
    }
    assert!(!staged_paths(&db, c, &image()?)?.is_empty());
    // t6430: reject a merge with unresolved entries before applying it.
    repo.run(&["read-tree", c2.hex().as_str()], b"")?;
    repo.run(&["read-tree", "-i", "-m", c0.hex().as_str(), c2.hex().as_str(), c1.hex().as_str()], b"")?;
    assert_eq!(image()?.conflicts().len(), 3);
    assert!(staged_paths(&db, c2, &image()?)?.iter().any(|p| p == b"a"));
    // The bind merge in t6430 is read-tree, not ort. Check all three
    // resulting indexes against independently constructed expected trees.
    repo.run(&["read-tree", "--reset", c1.hex().as_str()], b"")?;
    let mut expected = main.clone();
    for prefix in ["M/", "a1/", "z/"] {
        repo.run(&["read-tree", &format!("--prefix={prefix}"), c1.hex().as_str()], b"")?;
        expected.extend(main.iter().map(|(k, v)| (format!("{prefix}{k}"), v.clone())));
        let tree = materialize(&mut db, &mut Vec::new(), &expected)?;
        assert!(staged_paths(&db, tree, &image()?)?.is_empty());
    }
    Ok(())
}
#[test]
fn staged_merge_guard() -> Result<()> {
    preflight::<Sha1>()?;
    preflight::<Sha256>()
}

#[test]
fn staged_lookahead_survives_directory_jumps_deletions_and_conflicts() -> Result<()> {
    use fori_diff::{Intent, staged};
    use fori_index::{Edit, Entry, Flags, Index};

    struct Visit<'a, H: HashKind>(&'a Memory<H>, bool);
    impl<H: HashKind> ReadTrees<H> for Visit<'_, H> {
        fn visit_equal_leaves(&self) -> bool {
            self.1
        }
        fn read_tree(&self, id: Id<H>, out: &mut Vec<u8>) -> Result<()> {
            self.0.read_tree(id, out)
        }
    }
    fn check<H: HashKind>() -> Result<()> {
        let mut db = Memory::<H>::default();
        let file = db.add(0o100644, b"body".to_vec())?;
        let executable = Item { mode: 0o100755, ..file };
        let dir = Item { mode: DIRECTORY, id: db.tree(&[(b"a", file), (b"b", file)])? };
        let root = db.tree(&[
            (b"a", file),
            (b"b", file),
            (b"d.txt", file),
            (b"d", dir),
            (b"d0", file),
            (b"e", file),
            (b"f", file),
        ])?;
        let put = |path: &'static [u8], item: Item<H>, stage| {
            Edit::Put(Entry {
                path,
                stage,
                mode: item.mode,
                id: item.id,
                stat: Default::default(),
                flags: Flags { intent_to_add: path == b"g", ..Default::default() },
            })
        };
        let edits = [
            put(b"d/a", file, 0),
            put(b"d/b", file, 0),
            put(b"d0", executable, 0),
            put(b"e", file, 1),
            put(b"e", file, 2),
            put(b"e", executable, 3),
            put(b"f", file, 0),
            put(b"g", file, 0),
            put(b"z", file, 0),
        ];
        let index = Index::empty();
        let splice = index.splice(&edits, &Default::default())?;
        // Only the exact two-row count may skip d. Short and oversized
        // claims must descend without consuming either adjacent name.
        for count in [1, 2, 3] {
            let mut tree = format!("\0-1 1\nd\0{count} 0\n").into_bytes();
            tree.extend_from_slice(dir.id.as_bytes());
            let mut bytes = Vec::new();
            splice.write(Some(&tree), &mut bytes)?;
            let image = Image::open_for_diff(bytes)?;
            for visit in [false, true] {
                for intent in [Intent::Hide, Intent::Show] {
                    let mut actual = Vec::new();
                    db.trees.store(0, Relaxed);
                    staged(&Visit(&db, visit), Some(root), &image, intent, |change| {
                        actual.push((change.path.to_vec(), change.before, change.after, change.unmerged));
                        Ok(())
                    })?;
                    let mut expected = vec![
                        (b"a".to_vec(), Some(file), None, false),
                        (b"b".to_vec(), Some(file), None, false),
                        (b"d.txt".to_vec(), Some(file), None, false),
                    ];
                    if visit && count != 2 {
                        for name in [b"d/a", b"d/b"] {
                            expected.push((name.to_vec(), Some(file), Some(file), false));
                        }
                    }
                    expected.push((b"d0".to_vec(), Some(file), Some(executable), false));
                    expected.push((b"e".to_vec(), Some(file), None, true));
                    if visit {
                        expected.push((b"f".to_vec(), Some(file), Some(file), false));
                    }
                    if intent == Intent::Show {
                        expected.push((b"g".to_vec(), None, Some(file), false));
                    }
                    expected.push((b"z".to_vec(), None, Some(file), false));
                    assert_eq!(actual, expected);
                    assert_eq!(db.trees.load(Relaxed), if count == 2 { 1 } else { 2 });
                }
            }
        }
        Ok(())
    }
    check::<Sha1>()?;
    check::<Sha256>()
}

#[test]
fn duplicate_tree_entry() -> Result<()> {
    // Git t6422: a gitlink and tree with the same name on one side.
    let mut db = Memory::<Sha1>::default();
    let link = Item { mode: 0o160000, id: hash_object(ObjectKind::Commit, b"commit")? };
    let file = db.add(0o100644, b"hello".to_vec())?;
    let tree = Item { mode: DIRECTORY, id: db.tree(&[(b"requirements.txt", file)])? };
    let base = db.tree(&[(b"docs", link), (b"file.txt", file)])?;
    let left = db.tree(&[(b"docs", tree), (b"file.txt", file)])?;
    let right = db.tree(&[(b"docs", link), (b"docs", tree), (b"file.txt", file)])?;
    assert!(trees(&db, [base, left, right], &Options::default()).is_err());
    Ok(())
}
