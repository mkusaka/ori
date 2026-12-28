#![forbid(unsafe_code)]
use fori_core::{Error, HashKind, Id, ObjectKind, Result, hash_object};
use fori_diff::merge::{Kind, Objects, Options, by_path};
use fori_diff::{DIRECTORY, Item, ReadTrees, TreeEntry, append_entry};
use std::collections::BTreeMap;
mod batch;
mod drivers;
use fori_core::{Sha1, Sha256};
use fori_diff::merge::{Attributes, DriverInput, MergeDriver, Submodule};
use fori_diff::text::merge::Outcome;
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};

#[derive(Default)]
struct Memory<H: HashKind> {
    objects: BTreeMap<Id<H>, Vec<u8>>,
    trees: AtomicUsize,
    blobs: AtomicUsize,
    drivers: bool,
    history: Vec<Id<H>>,
}
impl<H: HashKind> Memory<H> {
    fn add(&mut self, mode: u32, data: Vec<u8>) -> Result<Item<H>> {
        let kind = if mode == DIRECTORY { ObjectKind::Tree } else { ObjectKind::Blob };
        let id = hash_object(kind, &data)?;
        self.objects.insert(id, data);
        Ok(Item { mode, id })
    }
    fn tree(&mut self, entries: &[(&[u8], Item<H>)]) -> Result<Id<H>> {
        let mut data = Vec::new();
        for &(name, item) in entries {
            append_entry(&mut data, TreeEntry { name, item })?;
        }
        Ok(self.add(DIRECTORY, data)?.id)
    }
    fn read(&self, id: Id<H>, out: &mut Vec<u8>) -> Result<()> {
        out.extend_from_slice(self.objects.get(&id).ok_or_else(|| id.missing())?);
        Ok(())
    }
}
impl<H: HashKind> ReadTrees<H> for Memory<H> {
    fn read_tree(&self, id: Id<H>, out: &mut Vec<u8>) -> Result<()> {
        self.trees.fetch_add(1, Relaxed);
        self.read(id, out)
    }
}
impl<H: HashKind> Objects<H> for Memory<H> {
    fn read_blob(&self, id: Id<H>, out: &mut Vec<u8>) -> Result<()> {
        self.blobs.fetch_add(1, Relaxed);
        self.read(id, out)
    }
    fn attributes(&self, path: &[u8], _: bool) -> Result<Attributes<'_>> {
        if !self.drivers {
            return Ok(Attributes::default());
        }
        let driver = match path {
            b"custom" => MergeDriver::Custom(b"test"),
            b"binary" => MergeDriver::Binary,
            b"union" => MergeDriver::Union,
            _ => MergeDriver::Text,
        };
        Ok(Attributes { driver, marker_size: 11 })
    }
    fn custom(&self, name: &[u8], input: DriverInput<'_>) -> Result<Outcome> {
        assert_eq!(name, b"test");
        assert_eq!(input.path, b"custom");
        assert_eq!(input.marker_size, 11);
        assert_eq!(input.labels, Options::default().labels);
        Ok(Outcome { data: input.data.concat(), conflicts: 0, binary: false })
    }
    fn renormalize(&self, _: &[u8], data: &mut Vec<u8>) -> Result<()> {
        data.retain(|&c| c != b'\r');
        Ok(())
    }
    fn submodule(&self, _: &[u8]) -> Result<Option<&dyn Submodule<H>>> {
        if self.history.is_empty() { Ok(None) } else { Ok(Some(self)) }
    }
}

fn sparse<H: HashKind>() -> Result<()> {
    let mut db = Memory::<H>::default();
    let old = db.add(0o100644, b"old\n".to_vec())?;
    let left = db.add(0o100644, b"left\n".to_vec())?;
    let right = db.add(0o100644, b"right\n".to_vec())?;
    // Keep fixture allocation identical for the two allocation-counter runs.
    use std::fmt::Write;
    let mut large = Vec::with_capacity(500_000);
    let mut name = String::with_capacity(6);
    let count = if std::env::var("FORI_MERGE_SMALL_CONTROL").as_deref() == Ok("1") { 1 } else { 10000 };
    for i in 0..count {
        name.clear();
        write!(name, "f{i:05}").map_err(|_| Error::invalid("name"))?;
        append_entry(&mut large, TreeEntry { name: name.as_bytes(), item: old })?;
    }
    let dir = db.add(DIRECTORY, large)?;
    // Remove the packed bytes, not just a read counter. All the merger
    // can see of these names is a single fixed-size opaque id.
    assert!(db.objects.remove(&dir.id).is_some());
    let mut root = |x, y| db.tree(&[(b"d.c", old), (b"d", dir), (b"x", x), (b"y", y)]);
    let base = root(old, old)?;
    let ours = root(left, old)?;
    let theirs = root(old, right)?;
    let expected = root(left, right)?;
    let other = root(right, old)?;
    let opts = Options::default();
    assert_eq!(by_path(&db, [base, base, theirs], &opts)?.root, theirs);
    assert_eq!(db.trees.load(Relaxed), 0);
    let result = fori_diff::merge::trees(&db, [base, ours, theirs], &opts)?;
    assert_eq!(result.plan.trees.len(), 1);
    assert!(result.plan.trees.contains_key(&expected));
    assert_eq!(result.root, expected);
    assert_eq!(result.plan.checkout, BTreeMap::from([(b"y".to_vec(), Some(right))]));
    let reads = (db.trees.load(Relaxed), db.blobs.load(Relaxed));
    eprintln!(
        "{}-byte ids, {} files, two edits: {} tree reads, {} blob reads; {count} unchanged entries unavailable, only root rebuilt",
        H::LEN,
        count + 3,
        reads.0,
        reads.1
    );
    assert_eq!(reads, (3, 0));
    let conflict = by_path(&db, [base, ours, other], &opts)?;
    assert_eq!(conflict.plan.conflicts.get(b"x".as_slice()), Some(&[Some(old), Some(left), Some(right)]));
    assert_eq!(
        conflict.plan.blobs.values().next().map(Vec::as_slice),
        Some(b"<<<<<<< ours\nleft\n=======\nright\n>>>>>>> theirs\n".as_slice())
    );
    Ok(())
}
#[test]
fn sparse_and_conflicted() -> Result<()> {
    sparse::<Sha1>()?;
    sparse::<Sha256>()
}
