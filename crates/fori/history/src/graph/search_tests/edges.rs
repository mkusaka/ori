use super::{Chunks, GETS, HashKind, Id, Image, Layer, Sha1, Sha256, Test, image};
use crate::graph::{EDGE_WORDS, HIGH, NONE, pages::Pages};

thread_local! {
    static WARNINGS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

fn layer<H: HashKind>(offset: usize, words: &[u32], skip: u32, paged: bool) -> Test<Layer<H>> {
    let mut data = vec![0; H::LEN];
    for word in [1, HIGH | skip, 4, 1] {
        data.extend_from_slice(&word.to_be_bytes());
    }
    let row = 0..data.len();
    data.resize(offset, 0);
    for word in words {
        data.extend_from_slice(&word.to_be_bytes());
    }
    let extra = offset..data.len();
    // Bytes following EDGE must not supply a missing terminator.
    data.extend_from_slice(&(HIGH | 2).to_be_bytes());
    WARNINGS.set(0);
    Ok(Layer {
        bytes: image(data, paged)?,
        chunks: Chunks { data: row, extra, ..Default::default() },
        checksum: Id::null(),
        start: 0,
        end: 4096,
        warn: |message| {
            assert_eq!(message, "error: commit-graph extra-edges pointer out of bounds");
            WARNINGS.set(WARNINGS.get() + 1);
        },
        bad_edges: std::sync::Once::new(),
        path: Default::default(),
        incompatible_bloom: false,
    })
}

#[test]
fn terminated_edges_resolve_global_positions_across_an_empty_layer() -> Test {
    for paged in [false, true] {
        let base = super::layer::<Sha256>(1024, &[10, 11], paged)?;
        let mut empty = super::layer::<Sha256>(1024, &[], paged)?;
        empty.start = 2;
        empty.end = 2;
        let mut top = super::layer::<Sha256>(4080, &[20, 21], paged)?;
        top.start = 2;
        top.end = 4;
        let graph = super::Graph { layers: vec![base, empty, top], corrected: false };
        // Skip a previous list, then stop before another marked word.
        let mut source = layer::<Sha256>(4088, &[HIGH | 3, 2, 0, HIGH | 3, HIGH | 4], 1, paged)?;
        source.start = 4;
        source.end = 5;
        let entry = source.entry(0, false).ok_or("crossing list")?;
        assert!(graph.parents(&entry).eq([11, 20, 10, 21].map(|n| Some(super::name(n)))));
        assert!(graph.resolve_parent(4).is_none());
        assert!(graph.resolve_parent(usize::MAX).is_none());
    }
    Ok(())
}

#[test]
fn wide_parent_lists_need_one_edge_view() -> Test {
    fn check<H: HashKind>() -> Test {
        let mut words = vec![HIGH | 7];
        words.extend(2..129);
        words.extend([HIGH | 129, 0, HIGH | 4096]);
        for (offset, paged) in [(1024, false), (1024, true), (16384, true)] {
            let layer = layer::<H>(offset, &words, 1, paged)?;
            GETS.set(0);
            EDGE_WORDS.set(0);
            let entry = layer.entry(0, false).ok_or("wide merge")?;
            assert!(entry.parents().eq(1..=129));
            assert_eq!(entry.extra.len(), 512);
            assert_eq!(EDGE_WORDS.get(), 128);
            eprintln!(
                "{} offset={offset} paged={paged}: {} views for CDAT and 128 edges",
                H::FORMAT.name(),
                GETS.get()
            );
            assert_eq!(GETS.get(), 2);
            assert_eq!(WARNINGS.get(), 0);
            if let Image::Paged(pages @ Pages::Lazy { .. }) = &layer.bytes {
                assert_eq!(pages.bytes_read(), 4160 + words.len() * 4 + 4);
            }
        }
        Ok(())
    }
    check::<Sha1>()?;
    check::<Sha256>()
}

#[test]
fn crossing_records_keep_the_original_page_limit_and_warning_order() -> Test {
    for offset in [4092, 16380] {
        for (length, marked, accepted, warnings) in [
            (16, true, true, 0),
            (17, true, true, 0),
            (17, false, false, 1),
            (18, true, false, 0),
            (18, false, false, 0),
        ] {
            let mut words = vec![2; length];
            if marked {
                *words.last_mut().ok_or("edge")? |= HIGH;
            }
            let paged = layer::<Sha256>(offset, &words, 0, true)?;
            for _ in 0..2 {
                assert_eq!(paged.entry(0, false).is_some(), accepted);
            }
            assert_eq!(WARNINGS.get(), warnings);
            if let Image::Paged(pages @ Pages::Lazy { .. }) = &paged.bytes {
                assert_eq!(pages.bytes_read(), 2 * 4160);
            }
            let full = layer::<Sha256>(offset, &words, 0, false)?;
            assert_eq!(full.entry(0, false).is_some(), marked);
        }
    }
    Ok(())
}

#[test]
fn unaligned_edge_offsets_match_growing_record_views() -> Test {
    let words: Vec<_> = (0..1100).map(|i| if i == 90 || i == 1099 { HIGH | 3 } else { 2 }).collect();
    for offset in [4091, 4092, 4093, 4094, 4095, 16383] {
        let layer = layer::<Sha1>(offset, &words, 0, true)?;
        for index in [0, 1, 2, 73, 74, 90, 91, 1098, 1099, 1100] {
            let start = offset + 4 * index;
            let mut expected = None;
            for end in (start + 4..=layer.chunks.extra.end).step_by(4) {
                let Some(prefix) = layer.bytes.get(start..end) else { break };
                if u32::from_be_bytes(*prefix.last_chunk().ok_or("word")?) >= HIGH {
                    expected = Some(prefix);
                    break;
                }
            }
            assert_eq!(layer.extra_parents(index), expected, "offset {offset}, index {index}");
        }
    }
    Ok(())
}

#[test]
fn only_complete_words_within_the_chunk_can_end_a_list() -> Test {
    for paged in [false, true] {
        for skip in [0, 1, 2, HIGH - 1] {
            let mut layer = layer::<Sha1>(1024, &[2, HIGH | 3], skip, paged)?;
            for missing in 0..=8 {
                layer.chunks.extra.end = 1032 - missing;
                let entry = layer.entry(0, false);
                assert_eq!(entry.is_some(), missing == 0 && skip < 2);
                assert_eq!(WARNINGS.get(), usize::from(entry.is_none()));
            }
        }
    }
    Ok(())
}

#[test]
fn full_scan_owns_each_edge_once_while_paged_reads_validate_one_row() -> Test {
    fn fixture(middle: (u32, u32), pointer: u32, edges: &[u32], paged: bool) -> Test<Layer<Sha1>> {
        let mut layer = super::layer::<Sha1>(1024, &[1, 2, 3], false)?;
        let Image::Full(mut data) = layer.bytes else { return Err("expected full layer".into()) };
        layer.start = 5;
        layer.end = 8;
        let start = data.len();
        for (a, b) in [(0, HIGH), middle, (1, HIGH | pointer)] {
            data.extend([0; 20]);
            for word in [a, b, 4, 1] {
                data.extend(word.to_be_bytes());
            }
        }
        layer.chunks.data = start..data.len();
        let start = data.len();
        for edge in edges {
            data.extend(edge.to_be_bytes());
        }
        layer.chunks.extra = start..data.len();
        layer.bytes = image(data, paged)?;
        Ok(layer)
    }
    let edges = [1, HIGH | 2, 3, HIGH | 4];
    for middle in [(NONE, NONE), (0, NONE), (0, 1), (5, 7)] {
        assert!(fixture(middle, 2, &edges, false)?.validate().is_some());
        assert!(fixture(middle, 2, &edges, true)?.entry(1, false).is_some());
    }
    for middle in [(NONE, 1), (NONE, HIGH), (HIGH, NONE), (0, NONE + 1), (6, NONE), (1, 6), (8, 2)] {
        assert!(fixture(middle, 2, &edges, false)?.validate().is_none());
        assert!(fixture(middle, 2, &edges, true)?.entry(1, false).is_none());
    }
    for pointer in [0, 1, 3] {
        assert!(fixture((0, NONE), pointer, &edges, false)?.validate().is_none());
        assert!(fixture((0, NONE), pointer, &edges, true)?.entry(2, false).is_some());
    }
    let mut trailing = fixture((0, NONE), 2, &[1, HIGH | 2, 3, HIGH | 4, HIGH], false)?;
    for _ in 0..4 {
        assert!(trailing.validate().is_none());
        trailing.chunks.extra.end -= 1;
    }
    assert!(trailing.validate().is_some());
    Ok(())
}

#[test]
fn paged_validation_still_rejects_self_and_out_of_range_parents() -> Test {
    for bad in [0, 4096, HIGH - 1] {
        for words in [[bad, HIGH | 2], [2, HIGH | bad]] {
            let layer = layer::<Sha256>(1024, &words, 0, true)?;
            assert!(layer.entry(0, false).is_none());
            assert_eq!(WARNINGS.get(), 0);
        }
    }
    Ok(())
}
