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
