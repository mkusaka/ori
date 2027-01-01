use fori_core::{Id, Result, Sha1};
use fori_diff::{Item, TreeEntry, TreeRuns, append_entry};

#[test]
fn repeated_tree_does_not_call_visitor_per_object() -> Result<()> {
    let mut bytes = Vec::new();
    let item = Item { mode: 0o100644, id: Id::<Sha1>::null() };
    for n in 0..1024 {
        let name = format!("file-{n:04}");
        append_entry(&mut bytes, TreeEntry { item, name: name.as_bytes() })?;
    }
    let mut runs = TreeRuns::default();
    let mut calls = 0;
    runs.scan(&bytes, |_: TreeEntry<'_, Sha1>| {
        calls += 1;
        Ok(true)
    })?;
    assert_eq!(calls, 1024);
    runs.scan(&bytes, |_| {
        calls += 1;
        Ok(true)
    })?;
    assert_eq!(calls, 1024, "a warm scan must not revisit settled edges");
    Ok(())
}
