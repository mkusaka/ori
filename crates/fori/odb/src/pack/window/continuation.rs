use super::*;
use crate::pack::decode_work::Refills;
use fori_core::{Sha1, Sha256};
use std::fs::File;

#[test]
fn one_window_continuations_keep_the_first_page_without_reading_it_again() -> io::Result<()> {
    fn check<H: HashKind>() -> io::Result<()> {
        let file = File::open(std::env::current_exe()?)?;
        let start = 12;
        for spare in [0, 65536] {
            for len in [4097, 4900, 8192, 24471, 65535, 65536] {
                let end = start + len;
                let mut window = Window::<H> { bytes: Vec::with_capacity(spare), ..Default::default() };
                let mut reads = Refills::default();
                let mut expected = vec![0; len as usize];
                file.read_exact_at(&mut expected, start)?;
                let mut actual = Vec::new();
                let mut cursor = window.cursor(Id::null(), Region { file: &file, pos: start, end });
                cursor.refills = Some(&mut reads);
                cursor.read_to_end(&mut actual)?;
                assert_eq!(actual, expected);
                assert_eq!((reads.calls, reads.bytes), (2, len));
                for offset in [0, 4095, 4096, len - 1, 1] {
                    let mut cursor = window.cursor(Id::null(), Region { file: &file, pos: start + offset, end });
                    cursor.refills = Some(&mut reads);
                    assert_eq!(cursor.fill_buf()?.first(), expected.get(offset as usize));
                }
                assert_eq!((reads.calls, reads.bytes), (2, len), "{} {start} {len}", H::FORMAT.name());
                assert_eq!((window.start, window.bytes.len()), (start, len as usize));
                assert!(window.previous.is_none());
                assert_eq!(window.bytes.capacity(), spare.max(len as usize));
            }
        }
        Ok(())
    }
    check::<Sha1>()?;
    check::<Sha256>()
}

#[test]
fn refill_stops_at_the_region_end_even_with_a_larger_backing_file() -> io::Result<()> {
    let file = File::open(std::env::current_exe()?)?;
    for capacity in [PAGE, 65536] {
        for spare in [0, PAGE, 65536] {
            for retained in [0, 12, 317] {
                for available in [1, 97, capacity - retained, capacity + 100] {
                    let pos = 8500;
                    let end = pos + available as u64;
                    let mut bytes = Vec::with_capacity(spare);
                    bytes.resize(retained, 0xab);
                    let mut expected = bytes.clone();
                    expected.resize(capacity.min(retained + available), 0);
                    file.read_exact_at(&mut expected[retained..], pos)?;
                    let suffix = refill(Region { file: &file, pos, end }, &mut bytes, capacity, retained, 0)?;
                    assert_eq!(suffix, 0);
                    assert_eq!(bytes, expected);
                }
            }
        }
    }
    Ok(())
}

#[test]
fn short_and_failed_appends_never_publish_spare_bytes() -> io::Result<()> {
    let file = File::open(std::env::current_exe()?)?;
    let eof = file.metadata()?.len();
    let directory = File::open(std::env::temp_dir())?;
    for capacity in [5000, 65536] {
        for spare in [PAGE, 65536] {
            let mut bytes = Vec::with_capacity(spare);
            bytes.resize(PAGE, 0xaa);
            let pos = eof - 127;
            let end = pos + (capacity - PAGE) as u64;
            let mut expected = bytes.clone();
            expected.resize(PAGE + 127, 0);
            file.read_exact_at(&mut expected[PAGE..], pos)?;
            refill(Region { file: &file, pos, end }, &mut bytes, capacity, PAGE, 0)?;
            assert_eq!(bytes, expected);
            refill(Region { file: &file, pos: eof, end }, &mut bytes, capacity, PAGE + 127, 0)?;
            assert_eq!(bytes, expected);
            assert!(refill(Region { file: &directory, pos: 0, end }, &mut bytes, capacity, PAGE, 0).is_err());
            assert!(bytes.is_empty());
        }
    }
    Ok(())
}

#[test]
fn a_gap_or_long_continuation_still_starts_a_fresh_scan() -> io::Result<()> {
    let file = File::open(std::env::current_exe()?)?;
    for (start, len, gap) in [(12, 65537, 0), (12, 65536, 1), (12, 24000, 4095), (9876, 24000, 0), (140_000, 44096, 0)]
    {
        let mut window = Window::<Sha1>::default();
        let end = start + len;
        let pos = start + PAGE as u64 + gap;
        let mut reads = Refills::default();
        for at in [start, pos] {
            let mut cursor = window.cursor(Id::null(), Region { file: &file, pos: at, end });
            cursor.refills = Some(&mut reads);
            let mut expected = [0; 20];
            file.read_exact_at(&mut expected, at)?;
            assert_eq!(cursor.fill_buf()?.first_chunk(), Some(&expected));
        }
        assert_eq!(window.start, pos);
        assert_eq!((reads.calls, reads.bytes), (2, len - gap));
    }
    Ok(())
}
