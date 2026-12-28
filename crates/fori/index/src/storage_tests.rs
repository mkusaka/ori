use super::*;
use fori_core::{ObjectKind, Sha1, hash_object};

fn entries(version: u32, rows: &[(&[u8], u8)]) -> Result<Image<Sha1>> {
    let mut bytes = b"DIRC".to_vec();
    bytes.extend_from_slice(&version.to_be_bytes());
    bytes.extend_from_slice(&(rows.len() as u32).to_be_bytes());
    let mut previous: &[u8] = b"";
    for &(path, stage) in rows {
        let e = Entry::<Sha1> {
            path,
            stage,
            mode: 0o100644,
            id: Id::null(),
            flags: Flags::default(),
            stat: StatData::default(),
        };
        encode::entry(&mut bytes, e, version == 4, previous)?;
        previous = path;
    }
    encode::finish::<Sha1>(&mut bytes, 0, true)?;
    Image::open(bytes, Timestamp::default(), false)
}

#[test]
fn ordinals_are_bound_to_one_open_image() -> Result<()> {
    let a = entries(2, &[(b"a", 0)])?;
    let b = entries(2, &[(b"b", 0)])?;
    let again = Image::<Sha1>::open(a.as_bytes().to_vec(), Timestamp::default(), false)?;
    let slot = a.slot(0).ok_or_else(bad)?;
    assert!(a.owns(slot));
    for other in [&b, &again] {
        assert_ne!(Some(slot), other.slot(0));
        assert!(!other.owns(slot));
        assert!(other.path(slot).is_err());
        assert!(other.entry(slot).is_err());
    }
    Ok(())
}

#[test]
fn order_and_directory_bounds() -> Result<()> {
    for version in [2, 3, 4] {
        for (a, b) in [(1, 1), (3, 2), (0, 1)] {
            assert!(entries(version, &[(b"a", a), (b"a", b)]).is_err());
        }
        assert!(entries(version, &[(b"b", 0), (b"a", 0)]).is_err());
        let img = entries(
            version,
            &[(b"a", 1), (b"a", 2), (b"a.c", 0), (b"a/b/c", 0), (b"a/b/z", 0), (b"a/d", 0), (b"a0", 0)],
        )?;
        assert_eq!(img.conflicts().map(Slot::index).collect::<Vec<_>>(), [0, 1]);
        assert_eq!(img.directory(b""), 0..7);
        assert_eq!(img.directory(b"a"), 3..6);
        assert_eq!(img.directory(b"a/b/"), 3..5);
        assert_eq!(img.directory(b"a/c"), 5..5);
        assert_eq!(img.directory(b"z"), 7..7);
    }
    Ok(())
}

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
        let storage = index.names().as_ptr();
        while let Some(entry) = cursor.advance()? {
            assert!(index.names().as_ptr_range().contains(&entry.path.as_ptr()));
            assert_eq!(storage, index.names().as_ptr());
        }
        for path in [b"path/to/a/file-255", b"path/to/a/file-004", b"path/to/a/file-130"] {
            assert_eq!(cursor.get(path, 0)?.map(|e| e.id), Some(id));
            assert_eq!(storage, index.names().as_ptr());
        }
        let mut out = Vec::with_capacity(index.as_bytes().len());
        let start = out.as_ptr();
        index
            .splice(&[Edit::Stat(b"path/to/a/file-127", StatData::default())], &WriteOptions::default())?
            .write(None, &mut out)?;
        assert_eq!(out.as_ptr(), start);
        assert_eq!(out, index.as_bytes());
        let edits = [
            Edit::Remove(b"path/to/a/file-001"),
            Edit::Stat(b"path/to/a/file-127", StatData { size: 17, ..Default::default() }),
        ];
        let plan = index.splice(&edits, &Default::default())?;
        assert_eq!(plan.pieces.len(), 4);
        let mut buf = b"prefix".to_vec();
        assert!(plan.write(Some(b"invalid"), &mut buf).is_err());
        assert_eq!(buf, b"prefix");
        let offsets = plan.write_with_offsets(None, &mut buf)?;
        let result = Index::<Sha1>::parse(buf.split_off(6))?;
        assert_eq!(offsets.len(), result.len());
        for (i, offset) in offsets.into_iter().enumerate() {
            assert_eq!(offset as usize, result.offset(i)?);
            assert_eq!(plan.entry(i)?, result.row(i)?);
        }
        assert_eq!(result.row(126)?.stat.size, 17);
        assert_eq!(
            result.bytes.get(result.offset(2)?..result.offset(126)?),
            index.bytes.get(index.offset(3)?..index.offset(127)?)
        );
    }
    Ok(())
}
