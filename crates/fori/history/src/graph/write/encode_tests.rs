use super::{Generation, Graph, HIGH, HashKind, Id, Plan, Row};
use fori_core::{Sha1, Sha256};

type Test<T = ()> = Result<T, Box<dyn std::error::Error>>;

thread_local! {
    pub(super) static VISITS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

fn id<H: HashKind>(rank: u32) -> Id<H> {
    let mut raw = H::Bytes::default();
    raw.as_mut().last_chunk_mut::<4>().expect("width").copy_from_slice(&rank.to_be_bytes());
    Id::from_bytes(raw.as_ref()).expect("width")
}

// Discovery is the reverse of output order, with adjacent and separated
// overflows and two distinct parent lists in the optional EDGE chunk.
fn plan<H: HashKind>() -> Plan<'static, H> {
    let mut rows = Vec::new();
    let mut edges = Vec::new();
    for rank in (0..129u32).rev() {
        let start = edges.len();
        let width = match rank {
            0 => 0,
            2 => 2,
            64 => 3,
            128 => 17,
            _ => 1,
        };
        for parent in (rank - width..rank).rev() {
            edges.push(128 - parent);
        }
        let delta = match rank {
            22 => u64::from(HIGH - 1),
            23 => u64::from(HIGH),
            24 | 100 => (1u64 << 33) + u64::from(rank),
            _ => 0,
        };
        let time = 4_300_000_000 + u64::from(rank);
        rows.push(Row {
            id: id(rank + 1),
            tree: id(rank + 200),
            position: rank,
            time,
            generation: Generation { level: rank + 1, date: time + delta },
            parents: start..edges.len(),
        });
    }
    Plan { base: None, start: 0, rows, order: (0..129).rev().collect(), edges }
}

#[test]
fn all_commit_chunks_share_one_sorted_pass() -> Test {
    fn check<H: HashKind>() -> Test {
        let plan = plan::<H>();
        for corrected in [true, false] {
            VISITS.set(0);
            let image = plan.encode(corrected, None)?;
            let visits = VISITS.get();
            eprintln!("{} corrected={corrected}: {} rows, {visits} sorted visits", H::FORMAT.name(), image.count);
            let graph = Graph::<H>::parse(image.bytes).ok_or("layer")?;
            assert!(graph.verify_checksums());
            let layer = graph.layers.first().ok_or("layer")?;
            assert_eq!(layer.chunks.extra.len(), 18 * 4);
            assert_eq!(layer.chunks.overflow.len(), if corrected { 3 * 8 } else { 0 });
            for row in &plan.rows {
                let entry = graph.find(row.id)?.ok_or("commit")?;
                assert_eq!(entry.tree, row.tree);
                assert_eq!(entry.time, row.time);
                assert_eq!(
                    entry.generation,
                    if corrected { row.generation.date } else { u64::from(row.generation.level) }
                );
                let end = row.position as usize;
                assert_eq!(
                    entry.parents().collect::<Vec<_>>(),
                    (end - row.parents.len()..end).rev().collect::<Vec<_>>()
                );
            }
            assert_eq!(visits, image.count);
        }
        Ok(())
    }
    check::<Sha1>()?;
    check::<Sha256>()
}

#[test]
fn sorted_octopus_keeps_distinct_level_and_date_maxima() -> Test {
    // Parent 1 supplies the depth; parent 2 supplies the date twice via EDGE.
    let mut plan = plan::<Sha256>();
    plan.rows.truncate(4);
    plan.order.clear();
    plan.edges = vec![1, 2, 3, 2, 3];
    let late = u64::from(HIGH) + 17;
    let inputs = [(2, 0..4, 1), (4, 4..5, 2), (1, 5..5, late), (3, 5..5, 3)];
    for (row, (key, parents, time)) in plan.rows.iter_mut().zip(inputs) {
        row.id = id(key);
        row.parents = parents;
        row.time = time;
        row.generation = Generation::default();
    }
    plan.generations()?;
    plan.sort_positions()?;
    assert_eq!(plan.order, [2, 0, 3, 1]);
    for (corrected, expected, maximum) in [(false, 3, 2), (true, late + 1, late)] {
        let graph = Graph::<Sha256>::parse(plan.encode(corrected, None)?.bytes).ok_or("layer")?;
        let child = graph.find(id(2))?.ok_or("child")?;
        assert_eq!(child.parents().collect::<Vec<_>>(), [3, 0, 2, 0]);
        let mut read = 0;
        for rank in child.parents() {
            let parent = graph.find(id(u32::try_from(rank)? + 1))?.ok_or("parent")?;
            read = read.max(parent.generation);
        }
        assert_eq!((read, child.generation), (maximum, expected));
        assert!(!super::dates::invalid(corrected, read, child.generation));
    }
    Ok(())
}

#[test]
fn edge_pointers_count_words_and_only_the_last_parent_is_tagged() -> Test {
    let image = plan::<Sha256>().encode(false, None)?;
    let graph = Graph::<Sha256>::parse(image.bytes).ok_or("graph")?;
    let layer = graph.layers.first().ok_or("layer")?;
    let data = layer.chunk(&layer.chunks.data).ok_or("CDAT")?;
    let extra = layer.chunk(&layer.chunks.extra).ok_or("EDGE")?;
    let read = |bytes: &[u8]| u32::from_be_bytes(bytes.try_into().expect("word"));
    for (rank, first, second) in
        [(0, super::NONE, super::NONE), (1, 0, super::NONE), (2, 1, 0), (64, 63, HIGH), (128, 127, HIGH | 2)]
    {
        let offset = rank * (Sha256::LEN + 16) + Sha256::LEN;
        assert_eq!(read(&data[offset..offset + 4]), first);
        assert_eq!(read(&data[offset + 4..offset + 8]), second);
    }
    let mut expected = vec![62, HIGH | 61];
    expected.extend((112..=126).rev());
    expected.push(HIGH | 111);
    assert_eq!(extra.chunks(4).map(read).collect::<Vec<_>>(), expected);
    Ok(())
}

#[test]
fn edge_ownership_survives_discovery_rotation_and_adjacent_equal_widths() -> Test {
    let mut graph = plan::<Sha1>();
    // Ranks 63 and 64 each contribute two words. Rank 128 contributes
    // sixteen more after a run of direct parents.
    let first = graph.edges.len();
    graph.edges.extend([128 - 62, 128 - 60, 128 - 59]);
    graph.rows[128 - 63].parents = first..graph.edges.len();
    let original = graph.encode(false, None)?;
    let count = graph.rows.len();
    graph.rows.rotate_left(65);
    for slot in &mut graph.edges {
        *slot = ((*slot as usize + count - 65) % count) as u32;
    }
    graph.order.clear();
    graph.sort_positions()?;
    let rotated = graph.encode(false, None)?;
    assert_eq!(original.bytes, rotated.bytes);
    let parsed = Graph::<Sha1>::parse(rotated.bytes).ok_or("graph")?;
    let layer = parsed.layers.first().ok_or("layer")?;
    assert_eq!(layer.chunks.extra.len(), 20 * 4);
    for (rank, parents) in [(63, vec![62, 60, 59]), (64, vec![63, 62, 61]), (128, (111..=127).rev().collect())] {
        let entry = parsed.find(id(rank + 1))?.ok_or("commit")?;
        assert_eq!(entry.parents().collect::<Vec<_>>(), parents);
    }
    Ok(())
}

#[test]
fn equal_dates_own_distinct_overflow_words_in_output_order() -> Test {
    let mut plan = plan::<Sha256>();
    let stamp = (1u64 << 34) + 17;
    for row in &mut plan.rows {
        // Identical dates at both ends, with a different overflow between them.
        (row.time, row.generation.date) = match row.position {
            0 | 128 => (stamp, stamp + 1),
            1 => (17, 17 + u64::from(HIGH - 1)),
            64 => (17, 17 + u64::from(HIGH)),
            _ => (17, 17),
        };
    }
    VISITS.set(0);
    let image = plan.encode(true, None)?;
    assert_eq!(VISITS.get(), plan.rows.len());
    let graph = Graph::<Sha256>::parse(image.bytes).ok_or("layer")?;
    let layer = graph.layers.first().ok_or("layer")?;
    let dates = layer.chunk(&layer.chunks.dates).ok_or("GDA2")?;
    let wide = layer.chunk(&layer.chunks.overflow).ok_or("GDO2")?;
    let repeated = (1u64 << 34) + 1;
    assert_eq!(wide, [repeated, u64::from(HIGH), repeated].map(u64::to_be_bytes).as_flattened());
    for (rank, row) in plan.rows.iter().rev().enumerate() {
        let expected = match rank {
            0 => HIGH,
            1 => HIGH - 1,
            64 => HIGH | 1,
            128 => HIGH | 2,
            _ => 0,
        };
        assert_eq!(dates.get(4 * rank..4 * rank + 4), Some(expected.to_be_bytes().as_slice()));
        let entry = graph.find(row.id)?.ok_or("commit")?;
        assert_eq!((entry.time, entry.generation), (17, row.generation.date));
    }
    Ok(())
}

#[test]
fn computed_dates_follow_sorted_parents_across_repeated_high_timestamps() -> Test {
    let mut plan = plan::<Sha1>();
    plan.rows.truncate(5);
    plan.order.clear();
    plan.edges = vec![1, 2, 3, 4];
    let wrap = 1u64 << 34;
    // Two identical roots, a direct date between them and a later root.
    // The child sorts before the parent that sets its corrected date.
    let inputs = [(2, 5), (5, wrap + 17), (3, 7), (1, wrap + 17), (4, wrap + 31)];
    for (row, (key, stamp)) in plan.rows.iter_mut().zip(inputs) {
        row.id = id(key);
        row.time = stamp;
        row.parents = if key == 2 { 0..4 } else { 4..4 };
        row.generation = Generation::default();
    }
    plan.generations()?;
    plan.sort_positions()?;
    assert_eq!(plan.order, [3, 0, 2, 4, 1]);
    let graph = Graph::<Sha1>::parse(plan.encode(true, None)?.bytes).ok_or("layer")?;
    let layer = graph.layers.first().ok_or("layer")?;
    let wide = layer.chunk(&layer.chunks.overflow).ok_or("GDO2")?;
    assert_eq!(wide, [wrap, wrap + 27, wrap, wrap].map(u64::to_be_bytes).as_flattened());
    let child = graph.find(id(2))?.ok_or("child")?;
    assert_eq!(child.parents().collect::<Vec<_>>(), [4, 2, 0, 3]);
    assert_eq!((child.time, child.generation), (5, wrap + 32));
    for (key, stamp) in inputs.into_iter().skip(1) {
        let parent = graph.find(id(key))?.ok_or("root")?;
        assert_eq!((parent.time, parent.generation), (stamp % wrap, stamp));
    }
    Ok(())
}

#[test]
fn fresh_layer_checks_every_generation_across_both_edge_lists() -> Test {
    let mut plan = plan::<Sha256>();
    plan.order.clear();
    let wrap = 1u64 << 34;
    for row in &mut plan.rows {
        row.generation = Generation::default();
        // The first octopus starts the overflow run. The last raises the
        // floor again, so reading its predecessor's delta would be wrong.
        row.time += match row.position {
            64 => wrap,
            128 => 2 * wrap,
            _ => 0,
        };
    }
    plan.generations()?;
    plan.sort_positions()?;
    let graph = Graph::<Sha256>::parse(plan.encode(true, None)?.bytes).ok_or("layer")?;
    let layer = graph.layers.first().ok_or("layer")?;
    assert_eq!(layer.chunks.extra.len(), 18 * 4);
    assert_eq!(layer.chunks.overflow.len(), 65 * 8);
    for rank in 0..129u32 {
        let entry = graph.find(id(rank + 1))?.ok_or("row")?;
        let stamp = 4_300_000_000 + u64::from(rank);
        let expected = stamp + u64::from(rank / 64) * wrap;
        assert_eq!((entry.time, entry.generation), (stamp, expected));
        let mut maximum = 0;
        for parent in entry.parents() {
            let read = graph.find(id(u32::try_from(parent)? + 1))?.ok_or("parent")?;
            maximum = maximum.max(read.generation);
        }
        let row = plan.rows.get(128 - rank as usize).ok_or("discovery row")?;
        assert_eq!(entry.parents().count(), row.parents.len());
        assert_eq!(entry.generation, row.time.max(maximum + 1));
    }
    Ok(())
}

#[test]
fn lookup_selects_the_computed_generation_in_a_nonzero_bucket() -> Test {
    let mut plan = plan::<Sha256>();
    plan.rows.truncate(4);
    plan.order.clear();
    plan.edges = vec![1, 2, 3];
    let key = |bucket, last| {
        let mut bytes = [0; 32];
        bytes[0] = bucket;
        bytes[31] = last;
        Id::<Sha256>::from_bytes(&bytes).expect("SHA-256 width")
    };
    let ids = [key(127, 9), key(255, 1), key(0, 1), key(127, 3)];
    for (i, (row, id)) in plan.rows.iter_mut().zip(ids).enumerate() {
        row.id = id;
        row.time = if i == 3 { 1 << 34 } else { 1 };
        row.parents = i..(i + 1).min(3);
        row.generation = Generation::default();
    }
    plan.generations()?;
    plan.sort_positions()?;
    assert_eq!(plan.order, [2, 3, 0, 1]);
    let graph = Graph::<Sha256>::parse(plan.encode(true, None)?.bytes).ok_or("layer")?;
    for (i, (id, parent)) in ids.into_iter().zip([Some(3), Some(0), Some(1), None]).enumerate() {
        let found = graph.find(id)?.ok_or("hit")?;
        assert_eq!(found.generation, (1u64 << 34) + 3 - i as u64);
        assert_eq!(found.parents().next(), parent);
    }
    assert!(graph.find(key(127, 6))?.is_none());
    assert!(graph.find(key(128, 1))?.is_none());
    Ok(())
}

#[test]
fn directory_counts_discovery_ids_but_emits_sorted_bytes() -> Test {
    let mut plan = plan::<Sha1>();
    plan.order.clear();
    plan.rows.truncate(5);
    plan.edges.clear();
    let keys = [(254, 8), (2, 4), (254, 1), (2, 9), (2, 3)];
    for (row, (first, last)) in plan.rows.iter_mut().zip(keys) {
        let mut bytes = [0; 20];
        bytes[0] = first;
        bytes[19] = last;
        row.id = Id::from_bytes(&bytes).expect("SHA-1 width");
        row.parents = 0..0;
        row.generation = Generation::default();
    }
    plan.generations()?;
    plan.sort_positions()?;
    let graph = Graph::<Sha1>::parse(plan.encode(true, None)?.bytes).ok_or("layer")?;
    let layer = graph.layers.first().ok_or("layer")?;
    let fan = layer.chunk(&layer.chunks.fanout).ok_or("OIDF")?;
    let names = layer.chunk(&layer.chunks.ids).ok_or("OIDL")?;
    assert_eq!((fan.len(), names.len()), (1024, 100));
    for (b, word) in fan.as_chunks::<4>().0.iter().enumerate() {
        let expected = keys.iter().filter(|(first, _)| usize::from(*first) <= b).count();
        assert_eq!(*word, u32::try_from(expected)?.to_be_bytes());
    }
    for (bytes, i) in names.as_chunks::<20>().0.iter().zip([4, 1, 3, 2, 0]) {
        let row = plan.rows.get(i).ok_or("discovery row")?;
        assert_eq!(bytes, row.id.as_bytes());
        assert_eq!(graph.find(row.id)?.ok_or("hit")?.generation, row.time);
    }
    Ok(())
}

#[test]
fn optional_chunks_must_fill_their_own_ranges_exactly() {
    // Keep the row count fixed while substituting a row with more or
    // fewer extra parents or corrected-date overflow words.
    for (rank, other) in [(64, 63), (63, 64), (128, 64), (64, 128), (22, 23), (23, 22)] {
        let mut changed = plan::<Sha256>();
        changed.order[rank] = changed.order[other];
        assert!(changed.encode(true, None).is_err(), "{rank} -> {other}");
    }
}

#[test]
fn malformed_plans_cannot_publish_a_partial_chunk() {
    let mut missing = plan::<Sha1>();
    missing.order.pop();
    assert!(missing.encode(true, None).is_err());
    let mut extra = plan::<Sha256>();
    extra.order.push(1);
    assert!(extra.encode(false, None).is_err());
    let mut parent = plan::<Sha1>();
    *parent.edges.first_mut().expect("edge") = u32::MAX;
    assert!(parent.encode(true, None).is_err());
    let mut date = plan::<Sha256>();
    date.rows.first_mut().expect("commit").generation.date = 0;
    assert!(date.encode(true, None).is_err());
}
