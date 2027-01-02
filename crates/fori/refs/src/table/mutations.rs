use super::{Snapshot, encode::Delta};
use crate::{PackedRefs, Peel, RefName, RefStore, Target, parse_loose, transaction::log_record};
use fori_core::{HashKind, Id, Result, Sha1, Sha256};
use std::{
    cell::RefCell,
    cmp::Reverse,
    fs,
    path::{Path, PathBuf},
};

#[test]
fn reload_survives_four_compactions_but_does_not_retry_corruption() -> Result<()> {
    let mut attempts = 0;
    let loaded = super::reload(|| {
        attempts += 1;
        Ok((attempts > 4).then_some(attempts))
    })?;
    assert_eq!(loaded, 5);
    let failure = super::reload::<()>(|| {
        attempts += 1;
        Err(fori_core::Error::corrupt("missing member of unchanged stack"))
    });
    assert!(failure.is_err());
    assert_eq!(attempts, 6);
    Ok(())
}

thread_local! {
    static REPLACE_LIST: RefCell<Option<(PathBuf, PathBuf)>> = const { RefCell::new(None) };
}

pub(super) fn after_list_open(path: &Path) {
    REPLACE_LIST.with_borrow_mut(|replacement| {
        if replacement.as_ref().is_some_and(|(live, _)| live == path) {
            let (_, draft) = replacement.take().expect("armed table list replacement");
            fs::rename(draft, path).expect("replace opened table list");
        }
    });
}

#[test]
fn lookup_restarts_after_the_open_table_list_is_replaced() -> std::result::Result<(), Box<dyn std::error::Error>> {
    let dir = std::env::temp_dir().join(format!("fori-list-generation-{}", std::process::id()));
    let table = dir.join("reftable");
    fs::create_dir_all(&table)?;
    let path = table.join("tables.list");
    let draft = table.join("draft");
    let head = RefName::new(b"HEAD")?;
    let new = Id::<Sha1>::parse("ab".repeat(20).as_bytes())?;
    let mut delta = Delta::<Sha1>::default();
    delta.refs.insert(b"HEAD".to_vec(), (1, Some(Target::Symbolic(b"refs/heads/unborn".to_vec()))));
    fs::write(table.join("old.ref"), delta.encode(1, 1, super::Settings::default())?)?;
    delta.refs.insert(b"HEAD".to_vec(), (2, Some(Target::Direct(new, Peel::Unknown))));
    fs::write(table.join("new.ref"), delta.encode(2, 2, super::Settings::default())?)?;
    for display in [false, true] {
        fs::write(&path, b"old.ref\n")?;
        fs::write(&draft, b"new.ref\n")?;
        REPLACE_LIST.set(Some((path.clone(), draft.clone())));
        let store = super::Reftable::<Sha1>::new(&dir);
        let got = if display { store.resolve_for_display(head) } else { store.resolve(head) };
        assert!(REPLACE_LIST.take().is_none(), "lookup must open the armed manifest");
        assert_eq!(got?.id, Some(new), "the old member still exists but is no longer advertised");
    }
    fs::write(&path, b"old.ref\n")?;
    let store = super::Reftable::<Sha1>::new(&dir);
    let first = store.point_view(false)?;
    assert!(std::sync::Arc::ptr_eq(&first, &store.point_view(false)?));
    fs::write(&draft, b"new.ref\n")?;
    REPLACE_LIST.set(Some((path.clone(), draft)));
    assert_eq!(store.resolve(head)?.id, Some(new));
    assert!(!std::sync::Arc::ptr_eq(&first, &store.point_view(false)?));
    // The same list cannot hide an in-place corruption or a replaced member.
    fs::write(table.join("new.ref"), b"corrupt")?;
    assert!(store.resolve(head).is_err());
    fs::remove_dir_all(dir)?;
    Ok(())
}

fn mutate(mut seed: u64, input: &[u8], mut read: impl FnMut(&[u8])) -> usize {
    let mut completed = 0;
    for _ in 0..4096 {
        let mut bytes = input.to_vec();
        for _ in 0..=seed % 4 {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            let pos = (seed as usize) % input.len();
            if seed.is_multiple_of(13) {
                bytes.truncate(pos);
            } else if let Some(byte) = bytes.get_mut(pos) {
                *byte ^= (seed >> 32) as u8;
            }
        }
        read(&bytes);
        completed += 1;
    }
    completed
}

fn check<H: HashKind>() -> Result<usize> {
    let name = b"refs/heads/main";
    let id = Id::<H>::parse("ab".repeat(H::LEN).as_bytes())?;
    let mut delta = Delta::default();
    delta.refs.insert(name.to_vec(), (1, Some(Target::Direct(id, Peel::Unknown))));
    delta.refs.insert(b"HEAD".to_vec(), (1, Some(Target::Symbolic(name.to_vec()))));
    delta.logs.insert(
        (name.to_vec(), Reverse(1)),
        Some(log_record(Id::null(), id, b"Test <test@example.org> 1700000000 +0000", b"commit: first")),
    );
    let table = delta.encode(1, 1, super::Settings::default())?;
    Snapshot::<H>::default().apply(&table)?;
    let tables = mutate(91, &table, |bytes| {
        let _ = Snapshot::<H>::default().apply(bytes);
    });
    let packed = format!(
        "# pack-refs with: peeled fully-peeled sorted \n{} refs/tags/v1\n^{}\n",
        id.hex().as_str(),
        id.hex().as_str()
    );
    let packed_count = mutate(37, packed.as_bytes(), |bytes| {
        let _ = PackedRefs::<H>::parse(bytes);
    });
    let [oid, symref] = [id.hex().as_bytes(), b"ref: refs/heads/main\n"].map(|data| {
        mutate(73, data, |bytes| {
            let _ = parse_loose::<H>(bytes);
        })
    });
    assert_eq!([tables, packed_count, oid, symref], [4096; 4]);
    eprintln!(
        "{} completed mutations: reftable={tables}, packed-refs={packed_count}, loose ID={oid}, loose symref={symref}",
        std::any::type_name::<H>()
    );
    Ok(tables + packed_count + oid + symref)
}

#[test]
fn mutated_tables_packed_and_loose() -> Result<()> {
    let total = check::<Sha1>()? + check::<Sha256>()?;
    assert_eq!(total, 32768);
    eprintln!("{total} completed mutation parses without panic");
    Ok(())
}

#[test]
fn expiry_may_replace_old_log_keys_but_not_reuse_a_table_range() -> Result<()> {
    let mut snapshot = Snapshot::<Sha1>::default();
    let mut base = Delta::<Sha1>::default();
    let name = b"refs/heads/main".to_vec();
    let id = Id::<Sha1>::parse("ab".repeat(20).as_bytes())?;
    let key = (name.clone(), Reverse(2));
    let entry = log_record(Id::null(), id, b"Test <test@example.org> 1700000000 +0000", b"initial");
    base.logs.insert(key.clone(), Some(entry.clone()));
    let settings = super::Settings::default();
    snapshot.apply(&base.encode(1, 4, settings)?)?;
    let mut expiry = Delta::<Sha1>::default();
    expiry.logs.insert(key, None);
    // Increasing maxima alone would accept both of these overlapping segments.
    for min in [3, 4] {
        assert!(snapshot.apply(&expiry.encode(min, 7, settings)?).is_err());
        assert_eq!((snapshot.min, snapshot.max), (Some(1), 4));
        assert_eq!(snapshot.logs.get(&name).and_then(|log| log.iter().next()), Some((&2, &entry)));
    }
    snapshot.apply(&expiry.encode(5, 7, settings)?)?;
    assert_eq!((snapshot.min, snapshot.max), (Some(1), 7));
    assert!(snapshot.logs.get(&name).is_none_or(|log| log.is_empty()));
    Ok(())
}

#[test]
fn indexed_object_and_ref_blocks_validate_pointers() -> Result<()> {
    let mut delta = Delta::<Sha1>::default();
    for i in 0..800u32 {
        let name = format!("refs/heads/topic-{i:04}");
        let id = Id::parse(format!("{i:08x}{}", "ab".repeat(16)).as_bytes())?;
        delta.refs.insert(name.into_bytes(), (1, Some(Target::Direct(id, Peel::Unknown))));
    }
    let bytes = delta.encode(1, 1, super::Settings::default())?;
    let mut loaded = Snapshot::<Sha1>::default();
    loaded.apply(&bytes)?;
    assert_eq!(loaded.refs.len(), 800);
    let mut footer = bytes.last_chunk::<44>().ok_or_else(|| fori_core::Error::invalid("missing footer"))?.as_slice();
    let mut field = || -> Result<usize> {
        let (value, tail) = footer.split_first_chunk::<8>().ok_or_else(|| fori_core::Error::invalid("short footer"))?;
        footer = tail;
        usize::try_from(u64::from_be_bytes(*value)).map_err(|_| fori_core::Error::invalid("offset out of bounds"))
    };
    let index = field()?;
    let objects = field()? >> 5;
    for (pos, kind) in [(index, b'i'), (objects, b'o')] {
        assert_eq!(bytes.get(pos), Some(&kind));
        let mut damaged = bytes.clone();
        if let Some(tag) = damaged.get_mut(pos) {
            *tag = b'x';
        }
        assert!(Snapshot::<Sha1>::default().apply(&damaged).is_err());
    }
    Ok(())
}
