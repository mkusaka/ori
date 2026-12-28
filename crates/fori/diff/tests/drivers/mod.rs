use super::*;
use fori_diff::merge::trees;

impl<H: HashKind> Submodule<H> for Memory<H> {
    fn contains(&self, id: Id<H>) -> Result<bool> {
        Ok(self.history.contains(&id))
    }
    fn is_ancestor(&self, old: Id<H>, new: Id<H>) -> Result<bool> {
        let position = |id| self.history.iter().position(|v| *v == id);
        Ok(position(old) < position(new))
    }
    fn has_common_merge(&self, _: Id<H>, _: Id<H>) -> Result<bool> {
        Ok(false)
    }
}

#[test]
fn submodule_forward_only() -> Result<()> {
    let mut db = Memory::<Sha256>::default();
    let mut ids = vec![];
    let mut tree = |body: &[u8]| {
        let id = hash_object(ObjectKind::Commit, body)?;
        ids.push(id);
        db.tree(&[(b"module", Item { mode: 0o160000, id })])
    };
    let base = tree(b"base")?;
    let a = tree(b"a")?;
    let b = tree(b"b")?;
    let opts = Options::default();
    let missing = trees(&db, [base, a, b], &opts)?;
    assert_eq!(
        missing.plan.messages.iter().map(|m| m.kind).collect::<Vec<_>>(),
        [Kind::SubmoduleNotInitialized, Kind::Contents]
    );
    db.history = ids;
    for roots in [[base, a, b], [base, b, a]] {
        let result = trees(&db, roots, &opts)?;
        assert_eq!(result.root, b);
        assert!(result.plan.clean());
        assert_eq!(result.plan.messages.first().map(|m| m.kind), Some(Kind::SubmoduleFastForward));
    }
    let rewind = trees(&db, [a, base, b], &opts)?;
    assert!(!rewind.plan.clean());
    assert_eq!(rewind.plan.messages.first().map(|m| m.kind), Some(Kind::SubmoduleRewind));
    Ok(())
}

#[test]
fn unavailable_strategy_and_callbacks_are_refused() -> Result<()> {
    use fori_core::Reason;
    use fori_diff::{merge::Renames, text::merge::Favor};
    let mut db = Memory::<Sha1>::default();
    let opts = Options { favor: Favor::Union, ..Options::default() };
    let unavailable = |e: Error| matches!(e.reason(), Reason::Unsupported(_));
    assert!(trees(&db, [Id::null(); 3], &opts).is_err_and(unavailable));
    let invalid = Options { renames: Some(Renames { minimum: 60001, ..Renames::default() }), ..Options::default() };
    assert!(trees(&db, [Id::null(); 3], &invalid).is_err_and(|e| matches!(e.reason(), Reason::Invalid(_))));
    assert_eq!(db.trees.load(Relaxed), 0);
    struct NoHooks(Memory<Sha1>);
    impl ReadTrees<Sha1> for NoHooks {
        fn read_tree(&self, id: Id<Sha1>, data: &mut Vec<u8>) -> Result<()> {
            self.0.read_tree(id, data)
        }
    }
    impl Objects<Sha1> for NoHooks {
        fn read_blob(&self, id: Id<Sha1>, data: &mut Vec<u8>) -> Result<()> {
            self.0.read_blob(id, data)
        }
        fn attributes(&self, _: &[u8], _: bool) -> Result<Attributes<'_>> {
            Ok(Attributes { driver: MergeDriver::Custom(b"unavailable"), ..Attributes::default() })
        }
    }
    let mut tree = |line: u8| {
        let item = db.add(0o100644, vec![line, b'\n'])?;
        db.tree(&[(b"file", item)])
    };
    let roots = [tree(b'a')?, tree(b'b')?, tree(b'c')?];
    let store = NoHooks(db);
    for renormalize in [false, true] {
        let result = trees(&store, roots, &Options { renormalize, ..Options::default() });
        let Err(error) = result else { return Err(Error::invalid("missing callback silently accepted")) };
        assert!(matches!(error.reason(), Reason::Unsupported(_)));
        assert!(error.to_string().contains(if renormalize { "renormalization" } else { "custom merge driver" }));
    }
    eprintln!(
        "rejected union as strategy and >100% similarity before tree reads; missing custom driver and renormalizer returned Unsupported"
    );
    Ok(())
}

#[test]
fn attributes_and_conversions() -> Result<()> {
    let mut db = Memory::<Sha1> { drivers: true, ..Memory::default() };
    let mut tree = |body: &[u8], extra: Option<&[u8]>| {
        let item = db.add(0o100644, body.to_vec())?;
        let mut files: Vec<(&[u8], _)> = vec![(b"binary", item), (b"custom", item)];
        if let Some(extra) = extra {
            files.push((b"drop", db.add(0o100644, extra.to_vec())?));
        }
        files.extend([(b"text".as_slice(), item), (b"union", item)]);
        db.tree(&files)
    };
    let roots = [tree(b"old\r\n", Some(b"same\r\n"))?, tree(b"our\r\n", None)?, tree(b"their\r\n", Some(b"same\n"))?];
    let result = trees(&db, roots, &Options { renormalize: true, ..Options::default() })?;
    let plan = result.plan;
    assert_eq!(plan.conflicts.keys().map(Vec::as_slice).collect::<Vec<_>>(), [b"binary".as_slice(), b"text"]);
    for data in [
        b"old\nour\ntheir\n".as_slice(),
        b"our\ntheir\n",
        b"our\n",
        b"<<<<<<<<<<< ours\nour\n===========\ntheir\n>>>>>>>>>>> theirs\n",
    ] {
        assert!(plan.blobs.contains_key(&hash_object(ObjectKind::Blob, data)?), "{}", String::from_utf8_lossy(data));
    }
    Ok(())
}
