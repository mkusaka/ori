use super::super::{Cursor, Table, WINDOW};
use super::{FileMode, Pins, Source, TempFile};
use crate::table::{Settings, encode::Delta};
use crate::{Peel, Target};
use fori_core::{HashKind, Id, Sha1, Sha256};
use std::{cmp::Reverse, io::Write, os::unix::fs::MetadataExt};

type Test<T = ()> = Result<T, Box<dyn std::error::Error>>;

fn open<H: HashKind>(bytes: &[u8], pins: Option<&mut Pins>) -> Test<Table> {
    let mut temp = TempFile::new(&std::env::temp_dir(), FileMode::Private)?;
    temp.file_mut().write_all(bytes)?;
    let file = temp.file().try_clone()?;
    temp.release_private()?;
    Ok(Table::open::<H>("fixture.ref".into(), file, bytes.len() as u64, pins)?)
}

fn records<H: HashKind>() -> Test<Delta<H>> {
    let mut layer = Delta::default();
    let id = Id::<H>::from_bytes(&vec![1; H::LEN]).ok_or("id")?;
    for i in 0..360 {
        let name = format!("refs/heads/topic-{i:04}").into_bytes();
        let target = match i % 5 {
            0 => None,
            1 => Some(Target::Direct(id, Peel::Unknown)),
            2 => Some(Target::Direct(id, Peel::Peeled(id))),
            _ => Some(Target::Symbolic(b"refs/heads/topic-0001".to_vec())),
        };
        layer.refs.insert(name, (1, target));
    }
    layer.logs.insert((b"refs/heads/topic-0000".to_vec(), Reverse(1)), None);
    Ok(layer)
}

fn compare<H: HashKind>(layer: &Delta<H>, block_size: usize) -> Test {
    let bytes = layer.encode(1, 1, Settings { block_size, ..Settings::default() })?;
    let mut pins = Pins::default();
    let inline = open::<H>(&bytes, Some(&mut pins))?;
    assert!(matches!(inline.file, Source::Bytes(_)));
    pins.memory = 4 * 1024 * 1024;
    let mut logs = Delta::<H>::default();
    logs.logs.clone_from(&layer.logs);
    let log = open::<H>(&logs.encode(1, 1, Settings::default())?, Some(&mut pins))?;
    assert!(!Cursor::<H>::default().seek(&log, b"", false)?);
    let spill = open::<H>(&bytes, Some(&mut pins))?;
    let Source::Shared { file, start, len } = &spill.file else { return Err("expected spill".into()) };
    assert!(*start > 0 && *len < bytes.len() as u64 && file.metadata()?.nlink() == 0);
    drop(pins);
    let disk = open::<H>(&bytes, None)?;
    let mut row = Cursor::<H>::default();
    for table in [&inline, &spill, &disk] {
        for from in [0, 139, 357] {
            let (start, _) = layer.refs.iter().nth(from).ok_or("start")?;
            assert!(row.seek(table, start, false)?);
            for (i, (name, (_, value))) in layer.refs.iter().skip(from).enumerate() {
                if i != 0 {
                    assert!(row.advance(table)?);
                }
                row.park(table)?;
                assert_eq!((&row.key, &row.target), (name, value));
                if std::ptr::eq(table, &inline) {
                    assert_eq!(row.buf.capacity(), 0);
                } else if std::ptr::eq(table, &spill) {
                    assert!(row.buf.capacity() <= WINDOW, "parked {} bytes", row.buf.capacity());
                }
            }
            assert_eq!(row.buf.capacity(), 0);
            assert!(!row.advance(table)?);
        }
    }
    Ok(())
}

#[test]
fn parked_cursors_follow_indexed_and_spilled_blocks() -> Test {
    for size in [256, 8192, 32768] {
        compare(&records::<Sha1>()?, size)?;
        compare(&records::<Sha256>()?, size)?;
    }
    Ok(())
}

#[test]
fn spill_refill_handles_a_single_record_larger_than_the_window() -> Test {
    let mut layer = records::<Sha256>()?;
    let large = format!("refs/heads/{}", "q".repeat(WINDOW * 2)).into_bytes();
    layer.refs.insert(b"refs/heads/topic-0002".to_vec(), (1, Some(Target::Symbolic(large.clone()))));
    layer.refs.insert(large, (1, None));
    compare(&layer, 65536)
}

#[test]
fn a_sibling_block_must_advance_the_key_even_after_parking() -> Test {
    use super::super::Input;
    use crate::table::Snapshot;

    let bytes = records::<Sha1>()?.encode(1, 1, Settings { block_size: 256, ..Settings::default() })?;
    let original = open::<Sha1>(&bytes, None)?;
    let root = usize::try_from(original.index)?;
    Snapshot::<Sha1>::default().apply(&bytes)?;
    for (sibling, kind) in [(256, b'r'), (root + 256, b'i')] {
        let mut damaged = bytes.clone();
        assert_eq!(damaged[sibling], kind);
        let mut record = Input(&damaged[sibling + 4..]);
        assert_eq!(record.len()?, 0);
        let len = record.len()? >> 3;
        let start = damaged.len() - record.0.len();
        let first = b"refs/heads/topic-0000";
        assert!(record.take(len)? > first.as_slice());
        damaged[start..start + len].copy_from_slice(first);
        let error = Snapshot::<Sha1>::default().apply(&damaged).expect_err("unordered sibling");
        assert!(error.to_string().contains("reftable key"), "{error}");
        let mut pins = Pins::default();
        let inline = open::<Sha1>(&damaged, Some(&mut pins))?;
        pins.memory = 4 * 1024 * 1024;
        let spill = open::<Sha1>(&damaged, Some(&mut pins))?;
        let disk = open::<Sha1>(&damaged, None)?;
        let mut cursor = Cursor::<Sha1>::default();
        for table in [&disk, &inline, &spill] {
            let failed = if kind == b'i' {
                cursor.seek(table, b"refs/z", false)
            } else {
                assert!(cursor.seek(table, first, false)?);
                loop {
                    cursor.park(table)?;
                    match cursor.advance(table) {
                        Ok(true) => continue,
                        other => break other,
                    }
                }
            };
            let error = failed.expect_err("cursor accepted reversed sibling");
            assert!(error.to_string().contains("reftable key"), "{error}");
            // A fresh seek is independent, including after a failed scan.
            assert!(cursor.seek(&original, first, false)?);
            assert_eq!(cursor.key, first);
        }
    }
    Ok(())
}

#[test]
fn a_later_root_block_cannot_descend_to_its_first_sibling() -> Test {
    use super::super::Input;
    let mut bytes = records::<Sha1>()?.encode(1, 1, Settings { block_size: 256, ..Settings::default() })?;
    let mut cursor = Cursor::<Sha1>::default();
    let original = open::<Sha1>(&bytes, None)?;
    assert!(!cursor.seek(&original, b"refs/z", false)?);
    let root = usize::try_from(original.index)?;
    let sibling = root + 256;
    assert_eq!(bytes[sibling], b'i');
    let mut record = Input(&bytes[sibling + 4..]);
    assert_eq!(record.len()?, 0);
    let suffix = record.len()? >> 3;
    record.take(suffix)?;
    let offset = bytes.len() - record.0.len();
    assert!(record.var()? < original.index);
    assert_eq!(bytes.len() - record.0.len() - offset, 2);
    // Encode the root itself as a two-byte child offset, still below this sibling.
    assert!((128..16512).contains(&root));
    bytes[offset] = 0x80 | u8::try_from((root >> 7) - 1)?;
    bytes[offset + 1] = (root & 127) as u8;
    let broken = open::<Sha1>(&bytes, None)?;
    assert!(cursor.seek(&broken, b"refs/z", false).is_err());
    Ok(())
}

#[test]
fn a_failed_refill_is_not_an_end_of_stack() -> Test {
    let bytes = records::<Sha1>()?.encode(1, 1, Settings { block_size: 32768, ..Settings::default() })?;
    let mut pins = Pins { memory: 4 * 1024 * 1024, spill: None };
    let table = open::<Sha1>(&bytes, Some(&mut pins))?;
    let mut row = Cursor::<Sha1>::default();
    assert!(row.seek(&table, b"", false)?);
    assert!(row.buf.capacity() > WINDOW);
    row.park(&table)?;
    assert_eq!(row.buf.len(), WINDOW);
    let Source::Shared { file, .. } = &table.file else { return Err("missing spill".into()) };
    file.set_len(0)?;
    loop {
        match row.advance(&table) {
            Ok(true) => row.park(&table)?,
            Ok(false) => return Err("ignored short read".into()),
            Err(error) => {
                assert!(error.to_string().contains("read reftable block"), "{error}");
                break;
            }
        }
    }
    Ok(())
}
