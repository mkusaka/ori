use super::*;
use crate::pack::{Entry, header};
use fori_core::{FileMode, Sha1, Sha256, TempFile};
use std::os::unix::fs::FileExt;

type Test = Result<(), Box<dyn std::error::Error>>;

#[test]
fn projected_width_agrees_with_the_full_size_parser() {
    let mut hits = 0;
    for first in 0..=255u8 {
        for end in 1..=10 {
            // Include overlong encodings, all continuation payload bits set,
            // and both sides of the tenth-byte overflow boundary.
            for last in [0, 1, 15, 16, 127, 128, 255] {
                let mut bytes = [0xff; 42];
                bytes[0] = first;
                bytes[end] = last;
                let mut input = bytes.as_slice();
                let full = header::<Sha1>(&mut input, 1234);
                let used = bytes.len() - input.len();
                let expected = match full {
                    Ok((Entry::Whole(ObjectKind::Blob), _)) if used < 10 => Some(used),
                    _ => None,
                };
                assert_eq!(blob_width(&bytes), expected, "{first:x} {end} {last:x}");
                if let Some(width) = expected {
                    hits += 1;
                    for split in 0..width {
                        assert_eq!(blob_width(&bytes[..split]), None);
                    }
                    assert_eq!(blob_width(&bytes[..width]), Some(width));
                }
            }
        }
    }
    assert_eq!(hits, 16 * 10 * 7 + 16 * 8 * 5);
}

#[test]
fn split_and_overflowing_sizes_stop_at_the_scalar_cursor() -> Test {
    let file = TempFile::new(&std::env::temp_dir(), FileMode::Private)?;
    let start = 12;
    for width in 1..=11 {
        let mut bytes = vec![0xff; width];
        bytes[0] = 0xbf;
        for last in [0, 15, 16, 127, 255] {
            bytes[width - 1] = if width == 1 { 0x30 | (last & 15) } else { last };
            let mut scalar = bytes.as_slice();
            let expected = header::<Sha256>(&mut scalar, start);
            let used = bytes.len() - scalar.len();
            file.file().write_all_at(&bytes, start)?;
            for split in 1..=width {
                let mut scan = Scan::buffered(file.file(), start + width as u64);
                // The first read ended in this header. A zero in stale spare
                // storage must not supply the missing terminator.
                scan.buffer.resize(SPAN, 0);
                scan.buffer[..split].copy_from_slice(&bytes[..split]);
                scan.region.pos = start + split as u64;
                scan.filled = split;
                let actual = scan.requested::<Sha256>(start, &[], &mut None, |_| Err(invalid()));
                assert_eq!(actual.is_ok(), expected.is_ok(), "{width} {last} {split}");
                assert_eq!(scan.projected, usize::from(width < 10 && split == width && expected.is_ok()));
                if let Ok(link) = actual {
                    assert_eq!(link, Link::Whole(ObjectKind::Blob));
                }
                let cursor = scan.region.pos - (scan.filled - scan.used) as u64;
                assert_eq!(cursor, start + used as u64);
                assert_eq!(scan.calls, u64::from(split < used));
            }
        }
    }
    Ok(())
}

#[test]
fn truncated_continuations_cannot_borrow_the_trailer() -> Test {
    let file = TempFile::new(&std::env::temp_dir(), FileMode::Private)?;
    let mut data = [0; 256];
    data[12] = 0x31;
    data[40..49].fill(0xbf);
    file.file().write_all_at(&data, 0)?;
    for end in 41..=49 {
        let mut scan = Scan::buffered(file.file(), end);
        let mut state = None;
        scan.requested::<Sha1>(12, &[40], &mut state, |_| Err(invalid()))?;
        assert_eq!(scan.region.pos, end);
        assert!(scan.requested::<Sha1>(40, &[], &mut state, |_| Err(invalid())).is_err());
        assert_eq!(scan.calls, 1);
    }
    Ok(())
}

#[test]
fn only_resident_blobs_skip_full_decoding_across_disjoint_spans() -> Test {
    let file = TempFile::new(&std::env::temp_dir(), FileMode::Private)?;
    let mut data = vec![0; 12];
    let mut offsets = Vec::new();
    for cluster in 0..3 {
        data.resize(12 + cluster * 32768, 0);
        for row in 0..64 {
            offsets.push(data.len() as u64);
            crate::produce::output::header_bytes(3, row * 91, &mut data);
            data.extend_from_slice(&[0x78; 15]);
        }
    }
    file.file().write_all_at(&data, 0)?;
    let mut scan = Scan::buffered(file.file(), data.len() as u64);
    for (i, &pos) in offsets.iter().enumerate() {
        let link = scan.requested::<Sha1>(pos, &offsets[i + 1..], &mut None, |_| Err(invalid()))?;
        assert_eq!(link, Link::Whole(ObjectKind::Blob));
        assert_eq!(scan.fill_buf()?.first(), Some(&0x78));
    }
    eprintln!("{} targets, {} reads, {} projected blob headers", offsets.len(), scan.calls, scan.projected);
    assert_eq!((scan.calls, scan.projected), (3, 189));
    Ok(())
}

#[test]
fn workers_project_only_whole_blob_slots() -> Test {
    let file = TempFile::new(&std::env::temp_dir(), FileMode::Private)?;
    let mut bytes = vec![0; 12];
    let mut offsets = Vec::new();
    let mut expected = Vec::new();
    for i in 0..64 {
        offsets.push(bytes.len() as u64);
        let (tag, kind) = match i {
            1 => (1, ObjectKind::Commit),
            17 => (2, ObjectKind::Tree),
            63 => (4, ObjectKind::Tag),
            _ => (3, ObjectKind::Blob),
        };
        crate::produce::output::header_bytes(tag, i * 333, &mut bytes);
        bytes.extend_from_slice(&[0x78; 16]);
        expected.push(kind);
    }
    file.file().write_all_at(&bytes, 0)?;
    for workers in 1..=MAX_WORKERS {
        let mut scan = Scan::buffered(file.file(), bytes.len() as u64);
        let slots = scan.parallel::<Sha1>(&offsets, workers, |_| Err(invalid()))?;
        assert_eq!(scan.calls, workers as u64);
        assert_eq!(slots.len(), offsets.len());
        for (mut slot, &kind) in slots.into_iter().zip(&expected) {
            assert_eq!(slot.is_blob(), kind == ObjectKind::Blob);
            assert_eq!(slot.unvisited(), Link::Whole(kind));
            slot.mark(12);
            assert!(!slot.is_blob());
        }
    }
    assert!(!Slot::from(Link::Ofs(12)).is_blob());
    assert!(!Slot::from(Link::Ref(12)).is_blob());
    Ok(())
}
