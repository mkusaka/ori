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
                let mut window = Window::<H> { bytes: Vec::with_capacity(spare).into(), ..Default::default() };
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
fn tree_read_ahead_only_limits_the_first_exact_continuation() -> io::Result<()> {
    let file = File::open(std::env::current_exe()?)?;
    let end = 600_000;
    for start in [12, 8777] {
        for spare in [0, 65536] {
            for (size, span) in [
                (Some(0), 16384),
                (Some(11264), 16384),
                (Some(11265), 32768),
                (Some(27648), 32768),
                (Some(27649), PAGE + 65536),
                (Some(u64::MAX), PAGE + 65536),
                (None, PAGE + 65536),
            ] {
                let mut window = Window::<Sha256> { bytes: Vec::with_capacity(spare).into(), ..Default::default() };
                let mut reads = Refills::default();
                let mut cursor = window.cursor(Id::null(), Region { file: &file, pos: start, end });
                cursor.refills = Some(&mut reads);
                let mut expected = vec![0; span + 65536];
                file.read_exact_at(&mut expected, start)?;
                assert_eq!(cursor.fill_buf()?, &expected[..PAGE]);
                cursor.consume(PAGE - 7);
                if let Some(n) = size {
                    cursor.tree_body(n);
                }
                // Repeated hits while parsing a header must not use the hint.
                assert_eq!(cursor.fill_buf()?, &expected[PAGE - 7..PAGE]);
                cursor.consume(7);
                assert_eq!(cursor.fill_buf()?, &expected[PAGE..span]);
                assert_eq!(cursor.refills.as_ref().map(|r| (r.calls, r.bytes)), Some((2, span as u64)));
                if span < 65536 {
                    assert_eq!(&*cursor.window.bytes, &expected[..span]);
                }
                // A compressed stream need not fit the advertised output size.
                cursor.consume(span - PAGE);
                assert_eq!(cursor.fill_buf()?, &expected[span..]);
                assert_eq!((reads.calls, reads.bytes), (3, expected.len() as u64));
            }
        }
    }
    Ok(())
}

#[test]
fn tree_hints_respect_other_streams_and_region_limits() -> io::Result<()> {
    let file = File::open(std::env::current_exe()?)?;
    let start = 8192;
    let next = start + PAGE as u64;
    for (other, gap, length, expected) in [
        (None, 1, 200_000, 65536),
        (None, 0, 65536, 65536 - PAGE),
        (None, 0, 65537, 16384 - PAGE),
        (Some(next + 160_000), 0, 300_000, 16384 - PAGE),
        (Some(next + 7000), 0, 200_000, 7000),
        (Some(next), 0, 200_000, 65536),
    ] {
        let end = start + length;
        let mut window = Window::<Sha1>::default();
        let pack = Id::null();
        window.cursor(pack, Region { file: &file, pos: start, end }).fill_buf()?;
        if let Some(other) = other {
            let mut bytes = vec![0; 65536];
            file.read_exact_at(&mut bytes, other)?;
            window.previous = Some((other, bytes.into()));
        }
        let mut reads = Refills::default();
        let pos = next + gap;
        let mut cursor = window.cursor(pack, Region { file: &file, pos, end });
        cursor.refills = Some(&mut reads);
        cursor.tree_body(7000);
        let mut bytes = vec![0; expected];
        file.read_exact_at(&mut bytes, pos)?;
        assert_eq!(cursor.fill_buf()?, bytes);
        let calls = u64::from(other != Some(pos));
        assert_eq!((reads.calls, reads.bytes), (calls, calls * expected as u64));
        if let Some(other) = other {
            let mut cursor = window.cursor(pack, Region { file: &file, pos: other, end });
            cursor.refills = Some(&mut reads);
            assert_eq!(cursor.fill_buf()?.len(), 65536);
            assert_eq!(reads.calls, calls);
        }
    }
    Ok(())
}

#[test]
fn a_small_tree_can_need_more_compressed_input_than_the_hint() -> std::result::Result<(), Box<dyn std::error::Error>> {
    use crate::loose::Decoder;
    use fori_core::{FileMode, TempFile};

    let guard = TempFile::new(&std::env::temp_dir(), FileMode::Private)?;
    let file = guard.file();
    let mut bytes = vec![0x78, 0x01];
    // Empty non-final stored blocks, then a final block and Adler-32.
    bytes.extend([0, 0, 0, 255, 255].repeat(4000));
    bytes.extend_from_slice(&[1, 0, 0, 255, 255, 0, 0, 0, 1]);
    let checksum = bytes.len() - 1;
    bytes.resize(90_000, 0xaa);
    for damaged in [false, true] {
        bytes[checksum] = u8::from(!damaged);
        file.write_all_at(&bytes, 12)?;
        let mut window = Window::<Sha1>::default();
        let mut cursor = window.cursor(Id::null(), Region { file, pos: 12, end: 90012 });
        cursor.fill_buf()?;
        let mut reads = Refills::default();
        cursor.refills = Some(&mut reads);
        cursor.tree_body(0);
        let mut decoder = Decoder::new(cursor);
        let mut buf = [0; 4096];
        let result = decoder.body(&mut buf, 0);
        if damaged {
            assert_eq!(result.unwrap_err().kind(), io::ErrorKind::InvalidData);
        } else {
            assert!(result?.is_empty());
            let mut cursor = decoder.into_inner();
            assert_eq!(cursor.region.pos, 12 + checksum as u64 + 1);
            assert_eq!(cursor.fill_buf()?.first(), Some(&0xaa));
        }
        assert_eq!((reads.calls, reads.bytes), (2, 12288 + 65536));
    }
    Ok(())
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
                    let mut bytes = Span::from(bytes);
                    let suffix = refill(Region { file: &file, pos, end }, &mut bytes, capacity, retained, 0)?;
                    assert_eq!(suffix, 0);
                    assert_eq!(&*bytes, expected);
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
            let mut bytes = Span::from(bytes);
            refill(Region { file: &file, pos, end }, &mut bytes, capacity, PAGE, 0)?;
            assert_eq!(&*bytes, expected);
            refill(Region { file: &file, pos: eof, end }, &mut bytes, capacity, PAGE + 127, 0)?;
            assert_eq!(&*bytes, expected);
            assert!(refill(Region { file: &directory, pos: 0, end }, &mut bytes, capacity, PAGE, 0).is_err());
            assert!(bytes.is_empty());
        }
    }
    Ok(())
}

#[test]
fn clipped_reads_keep_initialized_storage_without_exposing_it() -> io::Result<()> {
    let file = File::open(std::env::current_exe()?)?;
    let mut bytes = Span::from(vec![0xa5; 65536]);
    for (pos, len) in [(12, PAGE), (400_000, PAGE + 127), (13, 11), (300_000, 2 * PAGE)] {
        let end = pos + len as u64;
        refill(Region { file: &file, pos, end }, &mut bytes, 65536, 0, 0)?;
        let mut expected = vec![0; len];
        file.read_exact_at(&mut expected, pos)?;
        assert_eq!(&*bytes, expected);
        assert_eq!(bytes.storage.len(), 65536);
        assert_eq!(bytes.storage.last(), Some(&0xa5));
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
