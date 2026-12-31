use super::{Generation, Graph, HashKind, Id, Plan, Row};
use crate::graph::{EDGE_WORDS, HIGH, Image, Layer, pages::Pages};
use fori_core::{Sha1, Sha256};

type Test<T = ()> = Result<T, Box<dyn std::error::Error>>;

fn id<H: HashKind>(position: u32) -> Id<H> {
    let mut bytes = H::Bytes::default();
    bytes.as_mut().last_chunk_mut::<4>().expect("id").copy_from_slice(&position.to_be_bytes());
    Id::from_bytes(bytes.as_ref()).expect("id width")
}

fn octopus<H: HashKind>(width: u32, corrected: bool) -> Test<Vec<u8>> {
    let rows = (0..=width)
        .map(|position| {
            let merge = position == width;
            Row {
                id: id::<H>(position + 1),
                tree: id::<H>(position + 101),
                position,
                time: if merge { 10 } else { 4_000_000_000 },
                generation: Generation { level: if merge { 2 } else { 1 }, date: 4_000_000_000 + u64::from(merge) },
                parents: if merge { 0..width as usize } else { 0..0 },
            }
        })
        .collect();
    let plan = Plan { base: None, start: 0, rows, order: (0..=width as usize).collect(), edges: (0..width).collect() };
    Ok(plan.encode(corrected, None)?.bytes)
}

#[test]
fn repack_checks_the_last_parent_and_overflowing_corrected_date() -> Test {
    let bytes = octopus::<Sha256>(65, true)?;
    let graph = Graph::<Sha256>::parse(bytes.clone()).ok_or("graph")?;
    graph.check_repack_generations().ok_or("valid overflow")?;
    let chunks = &graph.layers.first().ok_or("layer")?.chunks;
    // Parent 64 is the final extra edge. Its corrected date now ties the
    // merge even though the topological levels are still exact.
    let mut tied = bytes.clone();
    tied.get_mut(chunks.dates.start + 64 * 4..)
        .and_then(|s| s.first_chunk_mut::<4>())
        .ok_or("last parent")?
        .copy_from_slice(&1u32.to_be_bytes());
    let tied = Graph::<Sha256>::parse(tied).ok_or("tied graph")?;
    assert!(tied.check_repack_generations().is_none());
    for delta in [3_999_999_989u64, 3_999_999_990, 3_999_999_991] {
        let mut changed = bytes.clone();
        changed.get_mut(chunks.overflow.clone()).ok_or("overflow")?.copy_from_slice(&delta.to_be_bytes());
        let candidate = Graph::<Sha256>::parse(changed).ok_or("candidate")?;
        assert_eq!(candidate.check_repack_generations().is_some(), delta > 3_999_999_990);
    }
    Ok(())
}

#[test]
fn generation_cursor_crosses_the_split_boundary_after_resuming() -> Test {
    let graph = Graph::<Sha256>::parse(octopus::<Sha256>(3, true)?).ok_or("base")?;
    // Positions 3 and 4 straddle the layer boundary. Row 1 suspends at 6,
    // whose only parent is the already completed first local row.
    for last in [3, 7] {
        let rows = [0..0, 0..4, 4..5]
            .into_iter()
            .enumerate()
            .map(|(i, parents)| Row {
                id: id(5 + i as u32),
                tree: id(105 + i as u32),
                position: i as u32,
                time: 10,
                generation: Generation::default(),
                parents,
            })
            .collect();
        let mut plan = Plan { base: Some(&graph), start: 4, rows, order: Vec::new(), edges: vec![3, 4, 6, last, 4] };
        super::generation_tests::EDGES.set(0);
        let result = plan.generations();
        assert_eq!(super::generation_tests::EDGES.get(), 5);
        assert_eq!(plan.rows[2].generation.level, 2);
        if last == 7 {
            assert!(result.is_err());
        } else {
            result?;
            let g = plan.rows[1].generation;
            assert_eq!((g.level, g.date), (3, 4_000_000_002));
            assert!(plan.order.is_empty());
        }
    }
    Ok(())
}

#[test]
fn shared_octopus_generation_does_not_revisit_extra_edges() -> Test {
    fn check<H: HashKind>() -> Test {
        for corrected in [true, false] {
            let graph = Graph::<H>::parse(octopus::<H>(65, corrected)?).ok_or("base")?;
            let layer = graph.layers.first().ok_or("layer")?;
            assert_eq!(
                layer.entry(65, corrected).ok_or("merge")?.parents().collect::<Vec<_>>(),
                (0..65).collect::<Vec<_>>()
            );
            EDGE_WORDS.set(0);
            for _ in 0..64 {
                let parent = graph.generation_at(65)?;
                assert_eq!(layer.parent_tree(65), Some(id(166)));
                assert_eq!(parent.level, 2);
                assert_eq!(parent.date, if corrected { 4_000_000_001 } else { 10 });
            }
            eprintln!("{} corrected={corrected}: 64 children, {} extra words", H::FORMAT.name(), EDGE_WORDS.get());
            assert_eq!(EDGE_WORDS.get(), 0);
            assert!(graph.generation_at(66).is_err());
            assert!(graph.generation_at(usize::MAX).is_err());
        }
        Ok(())
    }
    check::<Sha1>()?;
    check::<Sha256>()
}

fn paged(bytes: Vec<u8>) -> Test<Layer<Sha256>> {
    Layer::load(Image::Paged(Pages::Compact(bytes.into_boxed_slice())), &[]).ok_or_else(|| "paged layer".into())
}

#[test]
fn paged_parent_projections_still_validate_edges_and_date_overflow() -> Test {
    let bytes = octopus::<Sha256>(9, true)?;
    let layer = paged(bytes.clone())?;
    EDGE_WORDS.set(0);
    let generation = layer.parent_generation(9, true).ok_or("generation")?;
    assert_eq!((generation.level, generation.date), (2, 4_000_000_001));
    assert_eq!(layer.parent_tree(9), Some(id(110)));
    assert_eq!(EDGE_WORDS.get(), 16);
    for value in [9, 10, u32::MAX, HIGH | 9] {
        let mut damaged = bytes.clone();
        let edges = damaged.get_mut(layer.chunks.extra.clone()).ok_or("edges")?;
        edges.last_chunk_mut::<4>().ok_or("last")?.copy_from_slice(&u32::to_be_bytes(value));
        let base = paged(damaged)?;
        assert!(base.parent_tree(9).is_none());
        assert!(base.parent_generation(9, false).is_none());
        assert!(base.parent_generation(9, true).is_none());
    }
    let mut damaged = bytes;
    let dates = damaged.get_mut(layer.chunks.dates.clone()).ok_or("dates")?;
    dates.last_chunk_mut::<4>().ok_or("offset")?.copy_from_slice(&(HIGH | 1).to_be_bytes());
    let base = paged(damaged)?;
    assert!(base.parent_generation(9, true).is_none());
    assert_eq!(base.parent_generation(9, false).ok_or("raw")?.date, 10);
    assert_eq!(base.parent_tree(9), Some(id(110)));
    Ok(())
}

#[test]
fn full_layers_require_exactly_one_terminated_parent_list() -> Test {
    let bytes = octopus::<Sha1>(65, true)?;
    let graph = Graph::<Sha1>::parse(bytes.clone()).ok_or("base")?;
    let layer = graph.layers.first().ok_or("layer")?;
    let edges = layer.chunks.extra.clone();
    for i in 0..64 {
        let mut changed = bytes.clone();
        let byte = changed.get_mut(edges.start + 4 * i).ok_or("edge")?;
        *byte ^= (HIGH >> 24) as u8;
        assert!(Graph::<Sha1>::parse(changed).is_none(), "terminator {i}");
    }
    Ok(())
}
