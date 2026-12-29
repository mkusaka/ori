use super::*;
use crate::ObjectStore;
use fori_core::{ObjectKind, Sha1, Sha256};
use std::fs;

type Test = std::result::Result<(), Box<dyn std::error::Error>>;

fn compare<H: HashKind>(v1: bool) -> Test {
    let guard = TempFile::new(&std::env::temp_dir(), FileMode::Private)?;
    let dir = guard.path().with_extension("objects");
    fs::create_dir(&dir)?;
    let pack_dir = dir.join("pack");
    fs::create_dir(&pack_dir)?;
    let store = ObjectStore::<H>::open(&dir, &Default::default())?;
    let mut paths = Vec::new();
    for spill in [false, true] {
        let mut pack = store.open_pack(&Default::default(), 4096)?;
        let mut ids = Vec::new();
        for i in 0..41u32 {
            let id = pack.append(ObjectKind::Blob, &i.to_be_bytes())?;
            if spill && i % 5 == 4 {
                pack.entries.spill(&pack_dir)?;
            }
            ids.push(id);
        }
        let mut data = Vec::new();
        for (i, id) in ids.iter().enumerate() {
            let bytes = (i as u32).to_be_bytes();
            assert_eq!(pack.append(ObjectKind::Blob, &bytes)?, *id);
            assert_eq!(pack.read(id, &mut data)?, ObjectKind::Blob);
            assert_eq!(data, bytes);
        }
        // Reinstallation compares the complete .idx and .rev before accepting the shared pack.
        let result = pack.finish(&ReceiveOptions { index_v1: v1, ..Default::default() })?;
        assert_eq!(result.count, 41);
        paths.push(result.checksum);
    }
    assert_eq!(paths.first(), paths.last());
    assert_eq!(fs::read_dir(&pack_dir)?.count(), 3);
    drop(store);
    fs::remove_dir_all(dir)?;
    Ok(())
}
#[test]
fn spilled_catalog() -> Test {
    compare::<Sha1>(false)?;
    compare::<Sha1>(true)?;
    compare::<Sha256>(false)
}
