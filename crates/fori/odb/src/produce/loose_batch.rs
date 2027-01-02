use crate::{loose, set_loose_path};
use fori_core::{Error, HashKind, Id, ObjectKind, Result};
use std::{
    fs::File,
    path::{Path, PathBuf},
    thread,
};

pub(super) type Row<H> = (Id<H>, Option<(ObjectKind, u64, Option<Box<[u8]>>)>);

pub(super) fn read<H: HashKind>(root: &Path, ids: Vec<Id<H>>, threads: usize) -> Result<Vec<Row<H>>> {
    let workers = fori_core::threads(ids.len() / 256).min(if threads == 0 { 4 } else { threads }).max(1);
    let mut rows: Vec<_> = ids.into_iter().map(|id| (id, None)).collect();
    let chunk = rows.len().div_ceil(workers).max(1);
    let budget = (8 << 20) / workers;
    if workers == 1 {
        fill(root, &mut rows, budget)?;
    } else {
        thread::scope(|scope| {
            let jobs = rows
                .chunks_mut(chunk)
                .map(|rows| thread::Builder::new().spawn_scoped(scope, move || fill(root, rows, budget)))
                .collect::<std::io::Result<Vec<_>>>()
                .map_err(|e| Error::io("start loose object reader", root, e))?;
            for job in jobs {
                job.join().map_err(|_| Error::invalid("loose object reader panicked"))??;
            }
            Ok::<_, Error>(())
        })?;
    }
    Ok(rows)
}

fn fill<H: HashKind>(root: &Path, rows: &mut [Row<H>], mut budget: usize) -> Result<()> {
    let mut path = PathBuf::new();
    let mut input = Vec::new();
    let mut inflate = None;
    let mut buffer = Vec::new();
    for (id, row) in rows {
        set_loose_path(&mut path, root, id);
        // A peer may have moved this object into a pack. Let the normal
        // reader resolve an unavailable loose name against a fresh catalog.
        let Ok(file) = File::open(&path) else { continue };
        buffer.clear();
        let mut retained = false;
        let (kind, size) = loose::decode_with(
            loose::Input::new(file, &mut input),
            &mut inflate,
            &path,
            id,
            Some(&mut buffer),
            false,
            |_, _, size| {
                retained = size <= budget.min(64 << 10) as u64;
                Ok(retained)
            },
        )?;
        let data = retained.then(|| {
            budget -= buffer.len();
            Box::from(buffer.as_slice())
        });
        *row = Some((kind, size, data));
    }
    Ok(())
}

#[test]
fn retains_verified_bodies_but_not_oversized_or_missing_ones() -> std::result::Result<(), Box<dyn std::error::Error>> {
    use fori_core::{Sha1, hash_object};
    let dir = std::env::temp_dir().join(format!("fori-loose-batch-{}", std::process::id()));
    std::fs::create_dir(&dir)?;
    let store = crate::ObjectStore::<Sha1>::open(&dir, &crate::StoreOptions::default())?;
    let small = store.write(ObjectKind::Blob, b"small")?;
    let large = store.write(ObjectKind::Blob, &[0; 65537])?;
    let missing = hash_object::<Sha1>(ObjectKind::Blob, b"missing")?;
    let rows = read(&dir, vec![small, large, missing], 1)?;
    assert_eq!(rows[0].1.as_ref().and_then(|x| x.2.as_deref()), Some(b"small".as_slice()));
    assert!(matches!(rows[1].1, Some((ObjectKind::Blob, 65537, None))));
    assert!(rows[2].1.is_none());
    let path = crate::loose_path(&dir, &small);
    std::fs::remove_file(&path)?;
    std::fs::write(path, b"corrupt")?;
    assert!(read(&dir, vec![small], 1).is_err());
    std::fs::remove_dir_all(dir)?;
    Ok(())
}
