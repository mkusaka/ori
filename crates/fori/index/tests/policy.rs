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
    assert!(Index::<Sha1>::parse(plain).is_err());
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
    let compare = |mode, disk, options, changed| stat.compare(mode, &stat, disk, options, false, changed);
    assert_eq!(compare(0o100644, 0o100755, opts, false), Comparison::ModeChanged);
    assert_eq!(compare(0o100644, 0o100755, StatOptions { file_mode: false, ..opts }, false), Comparison::Clean);
    assert_eq!(compare(0o120000, 0o100644, opts, false), Comparison::TypeChanged);
    assert_eq!(compare(0o120000, 0o100644, StatOptions { symlinks: false, ..opts }, false), Comparison::Clean);
    assert_eq!(compare(0o160000, 0o040000, opts, false), Comparison::Clean);
    assert_eq!(compare(0o160000, 0o040000, opts, true), Comparison::DataChanged);
}
#[test]
fn racy_stat_update() -> Result<()> {
    let t = Timestamp { sec: 7, nsec: 1 };
    let stat = StatData { size: 7, mtime: t, ..Default::default() };
    let id = hash_object::<Sha1>(ObjectKind::Blob, b"content")?;
    let put =
        |path: &'static [u8], mode| Edit::Put(Entry { path, mode, stage: 0, flags: Default::default(), stat, id });
    let mut bytes = Vec::new();
    Index::empty().write(
        &[put(b"a", 0o100644), put(b"b", 0o100644), put(b"c", 0o160000), put(b"d", 0o100644)],
        &Default::default(),
        &mut bytes,
    )?;
    let opts = WriteOptions { timestamp: t, nanoseconds: true, racily_dirty: &[b"a", b"c", b"d"], skip_hash: false };
    let mut out = Vec::new();
    Index::<Sha1>::parse(bytes)?.write(
        &[Edit::Stat(b"d", StatData { mtime: Timestamp { sec: 7, nsec: 0 }, ..stat })],
        &opts,
        &mut out,
    )?;
    let index = Index::<Sha1>::parse(out)?;
    let mut cursor = index.cursor();
    for size in [0, 7, 7, 7] {
        assert_eq!(cursor.advance()?.map(|e| e.stat.size), Some(size));
    }
    Ok(())
}
