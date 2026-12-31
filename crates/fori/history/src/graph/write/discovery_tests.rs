use super::{Generation, Graph, HashKind, Id, Plan, Row};
use fori_core::{Sha1, Sha256};
use fori_odb::ObjectStore;
use std::collections::HashMap;

type Test<T = ()> = Result<T, Box<dyn std::error::Error>>;

thread_local! {
    pub(super) static SEARCHES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

fn id<H: HashKind>(n: u32) -> Id<H> {
    let mut bytes = H::Bytes::default();
    bytes.as_mut().last_chunk_mut::<4>().expect("id width").copy_from_slice(&n.to_be_bytes());
    Id::from_bytes(bytes.as_ref()).expect("id width")
}

fn layer<H: HashKind>(base: Option<&Graph<H>>, first: u32, count: u32) -> Test<Vec<u8>> {
    let start = base.map_or(0, |graph| graph.commit_ids().count());
    let rows = (0..count)
        .map(|i| Row {
            id: id::<H>(first + i),
            tree: id::<H>(1000),
            time: 1,
            generation: Generation { level: 1, date: 1 },
            parents: 0..0,
            position: start as u32 + i,
        })
        .collect();
    let plan = Plan { base, start, rows, edges: Vec::new(), order: (0..count as usize).collect() };
    Ok(plan.encode(true, None)?.bytes)
}

#[test]
fn newest_duplicate_distinguishes_entry_fallback_from_overflow_errors() -> Test {
    let mut graph = Graph::<Sha1>::parse(layer::<Sha1>(None, 10, 2)?).ok_or("base")?;
    let bytes = layer(Some(&graph), 9, 2)?;
    let mut upper = super::Layer::parse(bytes, &graph.layers).ok_or("upper")?;
    let dates = upper.chunks.dates.clone();
    let super::super::Image::Full(data) = &mut upper.bytes else { return Err("resident layer".into()) };
    data.get_mut(dates.start + 4..dates.end).ok_or("date")?.copy_from_slice(&8u32.to_be_bytes());
    graph.layers.push(upper);
    assert_eq!(graph.position(id(10)), Some(3));
    assert_eq!(graph.find(id(10))?.ok_or("newest")?.generation, 9);
    assert_eq!(graph.find(id(11))?.ok_or("base only")?.generation, 1);
    assert!(graph.find(id(12))?.is_none());

    // An unavailable offset falls through, but a readable bad pointer
    // must not let the older duplicate hide the diagnostic.
    graph.layers.last_mut().ok_or("upper")?.chunks.dates.end -= 4;
    assert_eq!(graph.find(id(10))?.ok_or("fallback")?.generation, 1);
    assert_eq!(graph.position(id(10)), Some(3));
    let upper = graph.layers.last_mut().ok_or("upper")?;
    upper.chunks.dates = dates.clone();
    let super::super::Image::Full(data) = &mut upper.bytes else { return Err("resident layer".into()) };
    data.get_mut(dates.start + 4..dates.end).ok_or("date")?.copy_from_slice(&0x8000_0000u32.to_be_bytes());
    for (overflow, expected) in [
        (0..0, "commit-graph requires overflow generation data but has none"),
        (8..15, "commit-graph overflow generation data is too small"),
    ] {
        graph.layers.last_mut().ok_or("upper")?.chunks.overflow = overflow;
        assert_eq!(graph.position(id(10)), Some(3));
        assert!(graph.find(id(10)).err().ok_or("expected diagnostic")?.to_string().ends_with(expected));
        assert_eq!(graph.find(id(9))?.ok_or("unaffected")?.generation, 1);
    }
    Ok(())
}

#[test]
fn repeated_base_tips_do_not_consume_the_threshold_or_repeat_searches() -> Test {
    fn check<H: HashKind>() -> Test {
        let store = ObjectStore::<H>::standalone()?;
        let base = Graph::parse(layer::<H>(None, 1, 96)?).ok_or("base")?;
        let mut tips: Vec<_> = (0..256).map(|i| id::<H>(1 + i % 4)).collect();
        SEARCHES.set(0);
        assert!(!Graph::needs_layer(&store, &tips, Some(&base), 1)?);
        eprintln!("{} 256 repeated tips: {} base searches", H::FORMAT.name(), SEARCHES.get());
        assert_eq!(SEARCHES.get(), 4);
        tips.extend([id(97), id(97), id(98)]);
        assert!(Graph::needs_layer(&store, &tips, Some(&base), 2)?);
        assert!(Graph::needs_layer(&store, &tips, Some(&base), 3).is_err());
        Ok(())
    }
    check::<Sha1>()?;
    check::<Sha256>()
}

#[test]
fn sorted_parent_positions_preserve_base_and_repeated_discovery_slots() -> Test {
    let mut graph = Graph::<Sha256>::parse(layer::<Sha256>(None, 101, 2)?).ok_or("base")?;
    let mut plan = Plan { base: Some(&graph), start: 2, rows: Vec::new(), edges: Vec::new(), order: Vec::new() };
    let mut slots = HashMap::new();
    // Discovery indices [0, 1, 2] have sorted ranks [2, 0, 1]. Reversing
    // the permutation would not be caught by a reverse-order fixture.
    for n in [30, 10, 20] {
        plan.intern(&mut slots, id(n))?;
    }
    for n in [102, 20, 10, 20, 101] {
        let pos = plan.intern(&mut slots, id(n))?;
        plan.edges.push(pos);
    }
    assert_eq!(plan.edges, [1, 4, 3, 4, 0]);
    plan.rows[0].parents = 0..5;
    plan.generations()?;
    plan.sort_positions()?;
    assert_eq!(plan.order, [1, 2, 0]);
    assert!(plan.position(5).is_err());
    let bytes = plan.encode(true, None)?.bytes;
    graph.layers.push(super::Layer::parse(bytes, &graph.layers).ok_or("upper")?);
    let entry = graph.find(id(30))?.ok_or("child")?;
    assert_eq!(entry.parents().collect::<Vec<_>>(), [1, 3, 2, 3, 0]);
    Ok(())
}

#[test]
fn split_reader_rejects_self_parents_after_sorting_in_either_field_or_edge() -> Test {
    let base = Graph::<Sha256>::parse(layer::<Sha256>(None, 101, 3)?).ok_or("base")?;
    let mut plan = Plan { base: Some(&base), start: 3, rows: Vec::new(), edges: Vec::new(), order: Vec::new() };
    let mut slots = HashMap::new();
    for n in [30, 10, 20] {
        plan.intern(&mut slots, id(n))?;
    }
    // Supply generations directly so even a self edge reaches the reader.
    for row in &mut plan.rows {
        row.generation = Generation { level: 1, date: 1 };
    }
    plan.sort_positions()?;
    // Child 30 moves from global 3 to 5. Base 2 equals its sorted local
    // index, and discovery slot 5 names another child, not itself.
    assert_eq!(plan.position(3)?, 5);
    for edges in [vec![2, 5], vec![2, 5, 4, 2]] {
        plan.rows[0].parents = 0..edges.len();
        plan.edges.clone_from(&edges);
        let valid = plan.encode(false, None)?;
        assert!(super::Layer::parse(valid.bytes, &base.layers).is_some());
        for (i, &original) in edges.iter().enumerate() {
            plan.edges[i] = 3;
            let invalid = plan.encode(false, None)?;
            assert!(super::Layer::parse(invalid.bytes, &base.layers).is_none(), "slot {i}");
            plan.edges[i] = original;
        }
    }
    Ok(())
}

#[test]
fn cached_positions_stay_global_and_local_to_one_discovery() -> Test {
    let mut graph = Graph::<Sha256>::parse(layer::<Sha256>(None, 101, 96)?).ok_or("base")?;
    let upper = layer(Some(&graph), 1, 96)?;
    graph.layers.push(super::Layer::parse(upper, &graph.layers).ok_or("upper")?);
    let mut plan = Plan { base: Some(&graph), start: 192, rows: Vec::new(), edges: Vec::new(), order: Vec::new() };
    let mut slots = HashMap::new();
    for _ in 0..2 {
        for rank in 0..96u32 {
            assert_eq!(plan.intern(&mut slots, id(101 + rank))?, rank);
            assert_eq!(plan.intern(&mut slots, id(1 + rank))?, 96 + rank);
            assert_eq!(plan.intern(&mut slots, id(201 + rank))?, 192 + rank);
        }
    }
    assert_eq!(plan.rows.len(), 96);
    assert_eq!(slots.len(), 96 + 64);
    for (i, row) in plan.rows.iter().enumerate() {
        assert_eq!(row.id, id(201 + i as u32));
        assert_eq!(row.position, 192 + i as u32);
    }
    let replacement = Graph::<Sha256>::parse(layer::<Sha256>(None, 1, 96)?).ok_or("replacement")?;
    let mut next = Plan { base: Some(&replacement), start: 96, rows: Vec::new(), edges: Vec::new(), order: Vec::new() };
    let mut fresh = HashMap::new();
    assert_eq!(next.intern(&mut fresh, id(1))?, 0);
    assert_eq!(next.intern(&mut fresh, id(101))?, 96);
    Ok(())
}
