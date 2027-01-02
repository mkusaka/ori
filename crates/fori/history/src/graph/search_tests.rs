use super::{Chunks, Graph, HashKind, Id, Image, Layer, pages::Pages};
use fori_core::{FileMode, Sha1, Sha256, TempFile};
use std::os::unix::fs::FileExt;

type Test<T = ()> = Result<T, Box<dyn std::error::Error>>;

thread_local! {
    pub(super) static GETS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

fn name<H: HashKind>(suffix: u32) -> Id<H> {
    let mut bytes = H::Bytes::default();
    bytes.as_mut().last_chunk_mut::<4>().expect("object name").copy_from_slice(&suffix.to_be_bytes());
    Id::from_bytes(bytes.as_ref()).expect("object name")
}

mod edges;

fn image(data: Vec<u8>, paged: bool) -> Test<Image> {
    if !paged {
        return Ok(Image::Full(data));
    }
    let file = TempFile::new(&std::env::temp_dir(), FileMode::Private)?;
    file.file().write_all_at(&data, 0)?;
    Ok(Image::Paged(Pages::open(file.path()).ok_or("open pages")?))
}

fn layer<H: HashKind>(offset: usize, names: &[u32], paged: bool) -> Test<Layer<H>> {
    let count = names.len();
    let mut data = (count as u32).to_be_bytes().repeat(256);
    data.resize(offset, 0);
    for &suffix in names {
        data.extend_from_slice(name::<H>(suffix).as_bytes());
    }
    let ids = offset..data.len();
    let start = data.len();
    for i in 1..=count {
        data.extend_from_slice(&(i as u32).to_be_bytes());
    }
    let index = start..data.len();
    let start = data.len();
    data.extend_from_slice(&[0, 0, 0, 2, 0, 0, 0, 7, 0, 0, 0, 10]);
    data.extend((0..count).map(|i| i as u8));
    let filters = start..data.len();
    Ok(Layer {
        bytes: image(data, paged)?,
        chunks: Chunks { fanout: 0..1024, ids, index, filters, ..Default::default() },
        checksum: Id::null(),
        start: 0,
        end: count,
        warn: |_| {},
        bad_edges: std::sync::Once::new(),
        path: Default::default(),
        incompatible_bloom: false,
    })
}

// Keep the scalar search's exact midpoint decisions even on malformed
// paged layers, which do not get eager full-image ordering checks.
fn scalar(names: &[u32], wanted: u32) -> Option<usize> {
    let (mut low, mut high) = (0, names.len());
    while low < high {
        let mid = low + (high - low) / 2;
        match names.get(mid)?.cmp(&wanted) {
            std::cmp::Ordering::Equal => return Some(mid),
            std::cmp::Ordering::Less => low = mid + 1,
            std::cmp::Ordering::Greater => high = mid,
        }
    }
    None
}

#[test]
fn clipped_buckets_preserve_midpoints_for_hits_misses_and_duplicate_rows() -> Test {
    fn check<H: HashKind>() -> Test {
        let mut names: Vec<_> = (0..259).map(|i| i * 2).collect();
        for damaged in [false, true] {
            if damaged {
                names.swap(2, 250);
                names.get_mut(115..143).ok_or("duplicate interval")?.fill(254);
            }
            for (offset, paged) in [(1036, false), (1036, true), (16380, true), (16384, true)] {
                let graph = Graph { layers: vec![layer::<H>(offset, &names, paged)?], corrected: false };
                let layer = graph.layers.first().ok_or("no layer")?;
                for wanted in 0..=519 {
                    let expected = scalar(&names, wanted);
                    assert_eq!(layer.locate(name(wanted)), expected);
                    let actual = graph.filter(name(wanted)).and_then(|f| f.bytes().first().copied());
                    assert_eq!(actual, expected.map(|i| i as u8));
                    let by_position =
                        expected.and_then(|i| graph.filter_at(i)).and_then(|f| f.bytes().first().copied());
                    assert_eq!(by_position, actual);
                }
            }
        }
        Ok(())
    }
    check::<Sha1>()?;
    check::<Sha256>()
}

#[test]
fn validated_ids_keep_their_ordinals_across_a_page_boundary() -> Test {
    fn check<H: HashKind>() -> Test {
        let names = [1, 4, 5, 7, 11, 18];
        let mut layer = layer::<H>(16384 - 2 * H::LEN - 1, &names, false)?;
        let Image::Full(mut data) = layer.bytes else { return Err("expected full layer".into()) };
        let start = data.len();
        for _ in names {
            data.resize(data.len() + H::LEN, 0);
            for word in [super::NONE, super::NONE, 4, 1] {
                data.extend(word.to_be_bytes());
            }
        }
        layer.chunks.data = start..data.len();
        layer.bytes = Image::Full(data.clone());
        assert!(layer.validate().is_some());
        for paged in [false, true] {
            layer.bytes = image(data.clone(), paged)?;
            for key in 0..=19 {
                assert_eq!(layer.locate(name(key)), names.iter().position(|&n| n == key));
            }
        }
        // Row two starts on the previous page. Changing only the last byte
        // of its successor must still invalidate a duplicate or inversion.
        let last = layer.chunks.ids.start + 4 * H::LEN - 1;
        for bad in [5, 3] {
            data[last] = bad;
            layer.bytes = Image::Full(data.clone());
            assert!(layer.validate().is_none());
        }
        Ok(())
    }
    check::<Sha1>()?;
    check::<Sha256>()
}

#[test]
fn clipped_nonzero_bucket_keeps_absolute_indices_and_skips_empty_neighbors() -> Test {
    let mut layer = layer::<Sha256>(3936, &(0..12).collect::<Vec<_>>(), false)?;
    let Image::Full(mut data) = layer.bytes else { return Err("expected full layer".into()) };
    for (i, word) in data[..1024].as_chunks_mut::<4>().0.iter_mut().enumerate() {
        let end = match i {
            0..=126 => 2u32,
            127..=254 => 10,
            _ => 12,
        };
        word.copy_from_slice(&end.to_be_bytes());
    }
    let mut keys = Vec::new();
    for (i, id) in data[layer.chunks.ids.clone()].as_chunks_mut::<32>().0.iter_mut().enumerate() {
        id[0] = match i {
            0..=1 => 0,
            2..=9 => 127,
            _ => 255,
        };
        keys.push(Id::from_bytes(id).ok_or("id")?);
    }
    // The first midpoint of bucket 127 is on the second page. A subsequent
    // clipped window can start at row 7, not at the bucket or table origin.
    for paged in [false, true] {
        layer.bytes = image(data.clone(), paged)?;
        for (i, &id) in keys.iter().enumerate() {
            assert_eq!(layer.locate(id), Some(i));
        }
        for byte in [1, 126, 128, 254] {
            GETS.set(0);
            assert_eq!(layer.locate(Id::from_bytes(&[byte; 32]).ok_or("absent")?), None);
            assert_eq!(GETS.get(), 1, "only the fanout");
        }
    }
    Ok(())
}

#[test]
fn corrected_dates_use_the_stored_time_and_only_the_selected_overflow_word() -> Test {
    let mut layer = layer::<Sha1>(1024, &[1, 2, 3, 4], false)?;
    let Image::Full(mut data) = layer.bytes else { return Err("expected full layer".into()) };
    let start = data.len();
    for word in [0x7fff_ffffu32, 0x8000_0001, 0x8000_0000, 0x8000_0002] {
        data.extend(word.to_be_bytes());
    }
    layer.chunks.dates = start..data.len();
    // The second wide word straddles a page. The third has only seven bytes.
    let start = 16384 - 12;
    data.resize(start, 0);
    let stamp = (1u64 << 34) - 1;
    data.extend(u64::MAX.to_be_bytes());
    data.extend((u64::MAX - stamp).to_be_bytes());
    data.extend([0; 7]);
    layer.chunks.overflow = start..data.len();
    let mut row = [0; 16];
    row[8..].copy_from_slice(&u64::MAX.to_be_bytes());
    for paged in [false, true] {
        layer.bytes = image(data.clone(), paged)?;
        GETS.set(0);
        assert_eq!(layer.dates(3, &row, false), Some((stamp, (1 << 30) - 1)));
        assert_eq!(GETS.get(), 0);
        assert_eq!(layer.dates(0, &row, true), Some((stamp, stamp + 0x7fff_ffff)));
        assert_eq!(GETS.get(), 1);
        assert_eq!(layer.dates(1, &row, true), Some((stamp, u64::MAX)));
        assert_eq!(GETS.get(), 3);
        assert_eq!(layer.dates(2, &row, true), None);
        assert_eq!(layer.dates(3, &row, true), None);
        assert_eq!(GETS.get(), 6);
        assert_eq!(layer.dates(0, &row[..15], false), None);
    }
    Ok(())
}

#[test]
fn chunk_directory_bounds_a_crossing_row_before_the_next_chunk() -> Test {
    let mut header = b"CGPH\x01\x02\x03\0".to_vec();
    for (tag, offset) in [(b"OIDL", 4080u64), (b"TEST", 4144), (b"CDAT", 4144), (b"\0\0\0\0", 4192)] {
        header.extend_from_slice(tag);
        header.extend_from_slice(&offset.to_be_bytes());
    }
    let chunks = Chunks::parse(&header, 3, 4192).ok_or("directory without payload")?;
    assert_eq!(chunks.ids, 4080..4144);
    assert_eq!(chunks.data, 4144..4192);
    let mut data = vec![0; 4192];
    data[4080..4112].fill(1);
    data[4112..4144].fill(2);
    data[4144..].fill(3);
    let image = image(data, true)?;
    assert_eq!(image.row(&chunks.ids, 0, 32), Some(&[1; 32][..]));
    assert_eq!(image.row(&chunks.ids, 1, 32), Some(&[2; 32][..]));
    assert_eq!(image.row(&chunks.data, 0, 48), Some(&[3; 48][..]));
    GETS.set(0);
    assert!(image.rows(&chunks.ids, 0..2, 32).is_none());
    assert!(image.row(&chunks.ids, 2, 32).is_none());
    assert!(image.row(&chunks.ids, usize::MAX, 32).is_none());
    assert_eq!(GETS.get(), 0);
    assert!(Chunks::parse(&header[..55], 3, 4192).is_none());
    for (pos, value) in [(12, 55u64), (24, 4079), (36, u64::MAX), (48, 4191)] {
        let mut bad = header.clone();
        bad[pos..pos + 8].copy_from_slice(&value.to_be_bytes());
        assert!(Chunks::parse(&bad, 3, 4192).is_none());
    }
    header[44] = 1;
    assert!(Chunks::parse(&header, 3, 4192).is_none());
    Ok(())
}

#[test]
fn overlap_is_only_used_for_rows_starting_in_the_borrowed_page() -> Test {
    let crossing = layer::<Sha256>(16380, &[0, 1, 2, 3], true)?;
    let image = &crossing.bytes;
    let ids = &crossing.chunks.ids;
    assert!(image.rows(ids, 0..2, 32).is_none());
    assert!(image.rows(ids, 0..1, 32).is_some());
    assert!(image.rows(ids, 1..4, 32).is_some());
    assert!(image.rows(ids, 3..5, 32).is_none());
    assert!(image.rows(ids, 1..usize::MAX, 32).is_none());
    assert!(image.rows(ids, 0..0, 32).is_none());
    let layer = layer::<Sha1>(16384 - 4 - 64 * Sha1::LEN, &(0..64).collect::<Vec<_>>(), true)?;
    let graph = Graph { layers: vec![layer], corrected: false };
    GETS.set(0);
    assert_eq!(graph.filter(name(1)).ok_or("cross-page filter")?.bytes(), &[1]);
    assert_eq!(GETS.get(), 6, "distinct offset pages still use two views");
    Ok(())
}

#[test]
fn midpoint_hit_does_not_load_the_rest_of_a_wide_bucket() -> Test {
    let layer = layer::<Sha256>(16384, &(0..513).collect::<Vec<_>>(), true)?;
    let Image::Paged(pages) = &layer.bytes else { unreachable!() };
    assert_eq!(pages.bytes_read(), 0);
    assert_eq!(layer.locate(name(256)), Some(256));
    assert_eq!(pages.bytes_read(), 2 * 4160, "only fanout and midpoint pages");
    Ok(())
}

#[test]
fn adjacent_filter_offsets_still_diagnose_the_end_before_the_start() -> Test {
    thread_local! {
        static WARNINGS: std::cell::RefCell<Vec<String>> = const { std::cell::RefCell::new(Vec::new()) };
    }
    for (start, end, expected) in [
        (5u32, 6u32, "offset (6) for changed-path filter at pos 1"),
        (5, 2, "offset (5) for changed-path filter at pos 0"),
        (2, 1, "decreasing changed-path index offsets (2 > 1)"),
    ] {
        let mut layer = layer::<Sha1>(1024, &[0, 1], false)?;
        layer.warn = |s| WARNINGS.with_borrow_mut(|warnings| warnings.push(s.to_owned()));
        let Image::Full(data) = &mut layer.bytes else { unreachable!() };
        data.get_mut(layer.chunks.index.clone())
            .ok_or("offsets")?
            .copy_from_slice([start, end].map(u32::to_be_bytes).as_flattened());
        let graph = Graph { layers: vec![layer], corrected: false };
        assert!(graph.filter(name(1)).is_none());
        let warnings = WARNINGS.take();
        assert_eq!(warnings.len(), 1);
        assert!(warnings.first().is_some_and(|w| w.contains(expected)), "{warnings:?}");
    }
    Ok(())
}

#[test]
fn bucket_and_filter_each_borrow_adjacent_rows_once() -> Test {
    fn check<H: HashKind>() -> Test {
        let names: Vec<_> = (0..64).map(|i| 2 * i).collect();
        for offset in [1024, 16384] {
            let layer = layer::<H>(offset, &names, true)?;
            GETS.set(0);
            assert_eq!(layer.locate(name(2)), Some(1));
            let lookup = GETS.get();
            let graph = Graph { layers: vec![layer], corrected: false };
            GETS.set(0);
            assert_eq!(graph.filter(name(2)).ok_or("filter")?.bytes(), &[1]);
            let filter = GETS.get();
            eprintln!("{} offset {offset}: {lookup} lookup views, {filter} filter views", H::FORMAT.name());
            assert_eq!((lookup, filter), (2, 5));
        }
        Ok(())
    }
    check::<Sha1>()?;
    check::<Sha256>()
}
