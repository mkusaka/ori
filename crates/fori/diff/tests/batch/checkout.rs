//! Independently apply the sparse checkout plan to a fully expanded tree.
use super::*;
use fori_diff::{
    TreeIter,
    merge::{Merged, Plan},
};

type Flat<H> = BTreeMap<Vec<u8>, Item<H>>;
fn expand<H: HashKind>(db: &Memory<H>, plan: &Plan<H>, flat: &mut Flat<H>, path: &[u8], item: Item<H>) -> Result<()> {
    if item.mode != DIRECTORY {
        flat.insert(path.to_vec(), item);
        return Ok(());
    }
    let data = plan
        .trees
        .get(&item.id)
        .or_else(|| db.objects.get(&item.id))
        .ok_or_else(|| Error::invalid("unpublished tree"))?;
    for entry in TreeIter::<H>::new(data) {
        let entry = entry?;
        let mut child = path.to_vec();
        if !child.is_empty() {
            child.push(b'/');
        }
        child.extend_from_slice(entry.name);
        expand(db, plan, flat, &child, entry.item)?;
    }
    Ok(())
}

pub(super) fn verify<H: HashKind>(db: &Memory<H>, ours: Id<H>, merged: &Merged<H>) -> Result<()> {
    let plan = &merged.plan;
    let root = |id| Item { mode: DIRECTORY, id };
    let mut actual = Flat::new();
    let mut expected = Flat::new();
    expand(db, plan, &mut actual, b"", root(ours))?;
    expand(db, plan, &mut expected, b"", root(merged.root))?;
    for path in plan.checkout.keys() {
        actual.retain(|key, _| {
            !path.is_empty() && key != path && !key.strip_prefix(path.as_slice()).is_some_and(|s| s.starts_with(b"/"))
        });
    }
    for (path, item) in &plan.checkout {
        if let Some(item) = item {
            expand(db, plan, &mut actual, path, *item)?;
        }
    }
    assert_eq!(actual, expected);
    Ok(())
}
