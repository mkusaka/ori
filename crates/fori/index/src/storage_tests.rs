use super::*;
use fori_core::{ObjectKind, Sha1, hash_object};

#[test]
fn reusable_storage() -> Result<()> {
    let id = hash_object::<Sha1>(ObjectKind::Blob, b"test")?;
    for version in [2u32, 3, 4] {
        let mut bytes = b"DIRC".to_vec();
        bytes.extend_from_slice(&version.to_be_bytes());
        bytes.extend_from_slice(&256u32.to_be_bytes());
        let mut previous = String::new();
        for i in 0..256 {
            let name = format!("path/to/a/file-{i:03}");
            let entry = Entry {
                path: name.as_bytes(),
                id,
                mode: 0o100644,
                stage: 0,
                stat: StatData::default(),
                flags: Flags { skip_worktree: version == 3, ..Default::default() },
            };
            encode::entry(&mut bytes, entry, version == 4, previous.as_bytes())?;
            previous = name;
        }
        encode::finish::<Sha1>(&mut bytes, 0, false)?;
        let index = Index::<Sha1>::parse(bytes)?;
        let mut cursor = index.cursor();
        let storage = cursor.scratch.as_ptr();
        while cursor.advance()?.is_some() {
            assert_eq!(storage, cursor.scratch.as_ptr());
        }
        for path in [b"path/to/a/file-255", b"path/to/a/file-004", b"path/to/a/file-130"] {
            assert_eq!(cursor.get(path, 0)?.map(|e| e.id), Some(id));
            assert_eq!(storage, cursor.scratch.as_ptr());
        }
        let mut out = Vec::with_capacity(index.as_bytes().len());
        let start = out.as_ptr();
        index.write(&[Edit::Stat(b"path/to/a/file-127", StatData::default())], &WriteOptions::default(), &mut out)?;
        assert_eq!(out.as_ptr(), start);
        assert_eq!(out, index.as_bytes());
    }
    Ok(())
}
