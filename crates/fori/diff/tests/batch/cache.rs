use super::*;
use fori_diff::merge::{DirectoryRenames, RenameCache, Renames, trees, trees_with_cache};

fn directory_chain<H: HashKind>(reverse: bool) -> Result<()> {
    let mut db = Memory::<H>::default();
    let anchor = db.add(0o100644, b"anchor\n".to_vec())?;
    let added = db.add(0o100644, b"added\n".to_vec())?;
    let edited = db.add(0o100644, b"edited\n".to_vec())?;
    let mut tree = |dir: &[u8], file| {
        let id = match file {
            None => db.tree(&[(b"a", anchor)])?,
            Some(item) => db.tree(&[(b"a", anchor), (b"b", item)])?,
        };
        db.tree(&[(dir, Item { mode: DIRECTORY, id })])
    };
    let base = tree(b"old", None)?;
    let upstream = tree(b"new", None)?;
    let pick = tree(b"old", Some(added))?;
    let expected = tree(b"new", Some(added))?;
    let next = tree(b"old", Some(edited))?;
    let final_tree = tree(b"new", Some(edited))?;
    let order = |base, a, b| if reverse { [base, b, a] } else { [base, a, b] };
    let mut cache = RenameCache::default();
    let options = Options {
        renames: Some(Renames { directories: DirectoryRenames::Apply, ..Renames::default() }),
        ..Options::default()
    };
    let first = trees_with_cache(&db, order(base, upstream, pick), &options, &mut cache)?;
    assert!(first.plan.clean());
    assert_eq!(first.root, expected);
    let second = trees_with_cache(&db, order(pick, first.root, next), &options, &mut cache)?;
    assert!(second.plan.clean());
    assert_eq!(second.root, final_tree);
    assert_eq!(cache.reused(), 1);
    Ok(())
}

#[test]
fn remember_directory_additions() -> Result<()> {
    directory_chain::<Sha1>(false)?;
    directory_chain::<Sha256>(true)
}

fn chain<H: HashKind>(reverse: bool) -> Result<()> {
    let mut db = Memory::<H>::default();
    let mut tree = |path: &[u8], first: &str, last: &str| {
        let data = format!("{first}\ncommon\nlines\nstay\nin\nplace\n{last}\n");
        let item = db.add(0o100644, data.into_bytes())?;
        db.tree(&[(path, item)])
    };
    let base = tree(b"old", "one", "end")?;
    let upstream = tree(b"new", "two", "end")?;
    let pick = tree(b"old", "one", "edit")?;
    let expected = tree(b"new", "two", "edit")?;
    let next = tree(b"old", "one", "more")?;
    let final_tree = tree(b"new", "two", "more")?;
    let order = |base, a, b| if reverse { [base, b, a] } else { [base, a, b] };
    let mut cache = RenameCache::default();
    let options = Options::default();
    let first = trees_with_cache(&db, order(base, upstream, pick), &options, &mut cache)?;
    assert_eq!(first.root, expected);
    assert!(first.plan.clean());
    assert_eq!(cache.reused(), 0);
    let roots = order(pick, first.root, next);
    db.blobs.store(0, Relaxed);
    let second = trees_with_cache(&db, roots, &options, &mut cache)?;
    let warm = db.blobs.swap(0, Relaxed);
    assert_eq!(cache.reused(), 1);
    assert_eq!(second.root, final_tree);
    let cold = trees(&db, roots, &options)?;
    assert_eq!(cold.root, second.root);
    let reads = db.blobs.load(Relaxed);
    assert!(warm < reads);
    eprintln!(
        "{} upstream side {}: {warm} cached vs {reads} cold blob reads",
        H::FORMAT.name(),
        if reverse { 2 } else { 1 }
    );
    let unrelated = trees_with_cache(&db, order(base, upstream, pick), &options, &mut cache)?;
    assert_eq!(unrelated.root, expected);
    assert_eq!(cache.reused(), 0);
    Ok(())
}
#[test]
fn remember_moves() -> Result<()> {
    chain::<Sha1>(false)?;
    chain::<Sha256>(true)
}
