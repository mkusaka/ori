#![forbid(unsafe_code)]
use fori_core::{ObjectKind, Result, Sha1, hash_object};
use fori_index::{Comparison, Edit, Entry, Index, StatData, StatOptions, Timestamp, WriteOptions};

#[test]
fn extension_case_and_checksum() -> Result<()> {
    let fixture = |tag: &[u8]| {
        let mut bytes = b"DIRC\0\0\0\x02\0\0\0\0".to_vec();
        bytes.extend_from_slice(tag);
        bytes.extend_from_slice(&[0; 24]);
        Index::<Sha1>::parse(bytes)
    };
    assert!(fixture(b"abcd").is_err());
    let mut plain = Vec::new();
    fixture(b"Abcd")?.rewrite(false, &mut plain)?;
    assert_eq!(plain, Index::<Sha1>::empty().as_bytes());
    if let Some(c) = plain.last_mut() {
        *c ^= 1;
    }
    assert!(Index::<Sha1>::parse(plain)?.verify_checksum().is_err());
    fixture(b"Abcd")?.verify_checksum()?;
    Index::<Sha1>::empty().verify_checksum()?;
    Ok(())
}
#[test]
fn comparisons() {
    let opts = StatOptions {
        check_stat: true,
        trust_ctime: true,
        file_mode: true,
        symlinks: true,
        nanoseconds: true,
        check_device: false,
    };
    let stat = StatData { size: 7, ..Default::default() };
    let later = StatData { ctime: Timestamp { sec: 1, nsec: 0 }, ..stat };
    assert!(!stat.matches(&later, opts));
    assert!(stat.matches(&later, StatOptions { trust_ctime: false, ..opts }));
    let minimal = StatOptions { check_stat: false, ..opts };
    let ns = Timestamp { sec: 0, nsec: 1 };
    for actual in [
        later,
        StatData { ino: 3, ..stat },
        StatData { uid: 4, ..stat },
        StatData { gid: 5, ..stat },
        StatData { mtime: ns, ..stat },
        StatData { ctime: ns, ..stat },
    ] {
        assert!(!stat.matches(&actual, opts));
        assert!(stat.matches(&actual, minimal));
    }
    assert!(!stat.matches(&StatData { size: 8, ..stat }, minimal));
    assert!(!stat.matches(&StatData { mtime: later.ctime, ..stat }, minimal));
    assert!(stat.matches(&StatData { mtime: ns, ctime: ns, ..stat }, StatOptions { nanoseconds: false, ..opts }));
    assert!(stat.matches(&StatData { dev: 7, ..stat }, opts));
    assert!(!stat.matches(&StatData { dev: 7, ..stat }, StatOptions { check_device: true, ..opts }));
    assert_eq!(StatData::stored_size(1u64 << 32), 0x8000_0000);
    assert_eq!(StatData::stored_size((1u64 << 32) + 7), 7);
    let compare = |mode, disk, options, changed| stat.compare(mode, &stat, disk, options, false, changed);
    assert_eq!(compare(0o100644, 0o100755, opts, false), Comparison::ModeChanged);
    assert_eq!(compare(0o100644, 0o100755, StatOptions { file_mode: false, ..opts }, false), Comparison::Clean);
    assert_eq!(compare(0o120000, 0o100644, opts, false), Comparison::TypeChanged);
    assert_eq!(compare(0o120000, 0o100644, StatOptions { symlinks: false, ..opts }, false), Comparison::Clean);
    assert_eq!(compare(0o160000, 0o040000, opts, false), Comparison::Clean);
    assert_eq!(compare(0o160000, 0o040000, opts, true), Comparison::DataChanged);
    assert_eq!(compare(0o100644, 0o100655, opts, false), Comparison::Clean);
    eprintln!(
        "stat: checkStat minimal/default, trustctime, uid/gid/inode/device, nanoseconds, fileMode owner x, symlink fallback, gitlink HEAD and 32-bit size passed"
    );
}
#[test]
fn null_id_requires_override_until_removed() -> Result<()> {
    let index = Index::<Sha1>::empty();
    let edits = [Edit::Put(Entry {
        path: b"broken",
        mode: 0o100644,
        stage: 0,
        flags: Default::default(),
        stat: Default::default(),
        id: fori_core::Id::null(),
    })];
    assert!(index.splice(&edits, &Default::default()).is_err());
    let opts = WriteOptions { allow_null: true, ..Default::default() };
    let mut bytes = Vec::new();
    index.splice(&edits, &opts)?.write(Some(b"ignored"), &mut bytes)?;
    let broken = Index::<Sha1>::parse(bytes)?;
    assert!(broken.extension(b"TREE").is_none());
    assert!(broken.splice(&[], &Default::default()).is_err());
    assert!(broken.splice(&[Edit::Remove(b"broken")], &Default::default())?.is_empty());
    Ok(())
}

#[test]
fn racy_stat_update() -> Result<()> {
    let t = Timestamp { sec: 7, nsec: 1 };
    let stat = StatData { size: 7, mtime: t, ..Default::default() };
    let id = hash_object::<Sha1>(ObjectKind::Blob, b"content")?;
    let put =
        |path: &'static [u8], mode| Edit::Put(Entry { path, mode, stage: 0, flags: Default::default(), stat, id });
    let mut bytes = Vec::new();
    Index::empty()
        .splice(
            &[put(b"a", 0o100644), put(b"b", 0o100644), put(b"c", 0o160000), put(b"d", 0o100644)],
            &Default::default(),
        )?
        .write(None, &mut bytes)?;
    let scan = fori_index::Image::<Sha1>::open_for_scan(bytes.clone(), t, |_| unreachable!())?;
    assert_eq!(scan.racy().iter().map(|s| s.index()).collect::<Vec<_>>(), [0, 1, 3]);
    let opts =
        WriteOptions { timestamp: t, nanoseconds: true, racily_dirty: &[b"a", b"c", b"d"], ..Default::default() };
    let mut out = Vec::new();
    Index::<Sha1>::parse(bytes)?
        .splice(&[Edit::Stat(b"d", StatData { mtime: Timestamp { sec: 7, nsec: 0 }, ..stat })], &opts)?
        .write(None, &mut out)?;
    let index = Index::<Sha1>::parse(out)?;
    let mut cursor = index.cursor();
    for size in [0, 7, 7, 7] {
        assert_eq!(cursor.advance()?.map(|e| e.stat.size), Some(size));
    }
    Ok(())
}
