use super::{Generation, Plan, Row, dates::MAX_LEVEL};
use fori_core::{Id, Result, Sha1};
use std::cell::Cell;

thread_local! {
    pub(super) static EDGES: Cell<usize> = const { Cell::new(0) };
    pub(super) static STEPS: Cell<usize> = const { Cell::new(0) };
    static PEAK: Cell<usize> = const { Cell::new(0) };
}

pub(super) fn observe<T>(frames: &[T]) {
    PEAK.set(PEAK.get().max(std::mem::size_of_val(frames)));
}

fn plan(parents: &[Vec<u32>]) -> Plan<'static, Sha1> {
    let mut edges = Vec::new();
    let mut rows = Vec::new();
    for (index, list) in parents.iter().enumerate() {
        let start = edges.len();
        edges.extend(list);
        rows.push(Row {
            id: Id::null(),
            tree: Id::null(),
            position: index as u32,
            parents: start..edges.len(),
            generation: Generation::default(),
            time: (index as u64 * 31) % 101,
        });
    }
    Plan { base: None, start: 0, rows, edges, order: Vec::new() }
}

#[test]
fn linear_generations_need_no_extra_frames_or_edge_replays() -> Result<()> {
    let mut parents: Vec<_> = (1..129).map(|p| vec![p]).collect();
    parents.push(Vec::new());
    let mut graph = plan(&parents);
    PEAK.set(0);
    EDGES.set(0);
    graph.generations()?;
    eprintln!("129 rows: {} auxiliary frame bytes, {} edge reads", PEAK.get(), EDGES.get());
    assert_eq!(PEAK.get(), 0);
    assert_eq!(EDGES.get(), 128);
    assert_eq!(STEPS.get(), 257);
    assert_eq!(graph.rows[0].generation.level, 129);
    assert!(graph.order.is_empty());
    Ok(())
}

#[test]
fn nested_merges_resume_after_the_exact_parent_and_keep_both_maxima() -> Result<()> {
    for seed in 0..32u32 {
        let mut state = seed;
        let mut parents = Vec::new();
        for child in 0..65u32 {
            let mut edges = Vec::new();
            if child < 64 {
                edges.push(child + 1);
                for _ in 0..(state % 5) {
                    state = state.wrapping_mul(1664525).wrapping_add(1013904223);
                    edges.push(child + 1 + state % (64 - child));
                }
                if child % 2 == 0 {
                    edges.reverse();
                }
            }
            state = state.wrapping_mul(1664525).wrapping_add(1013904223);
            parents.push(edges);
        }
        let mut graph = plan(&parents);
        let mut expected = vec![(0u32, 0u64); parents.len()];
        for (child, list) in parents.iter().enumerate().rev() {
            let level = list.iter().map(|&p| expected[p as usize].0).max().unwrap_or(0) + 1;
            let date = list.iter().map(|&p| expected[p as usize].1).max().unwrap_or(0) + 1;
            expected[child] = (level, date.max(graph.rows[child].time));
        }
        EDGES.set(0);
        graph.generations()?;
        assert_eq!(graph.rows.iter().map(|r| (r.generation.level, r.generation.date)).collect::<Vec<_>>(), expected);
        assert_eq!(EDGES.get(), graph.edges.len());
        assert!(graph.order.is_empty());
    }
    Ok(())
}

#[test]
fn wide_merges_and_disconnected_tips_reuse_the_path_buffer() -> Result<()> {
    let mut parents = vec![(1..=64).collect()];
    parents.resize(65, Vec::new());
    parents.push(vec![0, 63, 66]);
    parents.push(vec![67]);
    parents.push(Vec::new());
    let mut graph = plan(&parents);
    EDGES.set(0);
    PEAK.set(0);
    graph.generations()?;
    assert_eq!(graph.rows[0].generation.level, 2);
    assert_eq!(graph.rows[65].generation.level, 3);
    assert_eq!(EDGES.get(), 68);
    assert_eq!(STEPS.get(), 68 + 66);
    assert_eq!(PEAK.get(), size_of::<(usize, Generation)>());
    assert!(graph.order.is_empty());
    let buffer = graph.order.as_ptr();
    graph.order.extend(0..graph.rows.len());
    assert_eq!(graph.order.as_ptr(), buffer);
    Ok(())
}

#[test]
fn resumed_merges_preserve_separate_level_and_date_sources() -> Result<()> {
    let mut graph = plan(&[vec![1, 2, 3, 1], vec![], vec![4], vec![], vec![]]);
    graph.rows[1].generation = Generation { level: MAX_LEVEL, date: 5 };
    graph.rows[3].time = 500;
    graph.rows[4].time = 700;
    graph.generations()?;
    assert_eq!(graph.rows[0].generation.level, MAX_LEVEL);
    assert_eq!(graph.rows[0].generation.date, 702);
    assert_eq!(graph.rows[2].generation.date, 701);
    assert_eq!(graph.rows[3].generation.date, 500);
    Ok(())
}

#[test]
fn saturated_levels_do_not_saturate_corrected_dates_on_resume() -> Result<()> {
    // The last parent is discovered through a linear chain while a merge is suspended.
    let mut graph = plan(&[vec![1, 2], vec![], vec![3], vec![4], vec![]]);
    graph.rows[1].generation = Generation { level: MAX_LEVEL - 1, date: 1 };
    graph.rows[4].time = u64::MAX - 3;
    graph.rows[0].time = u64::MAX - 1;
    EDGES.set(0);
    graph.generations()?;
    assert_eq!(EDGES.get(), 4);
    assert_eq!(graph.rows[0].generation.level, MAX_LEVEL);
    assert_eq!(graph.rows[0].generation.date, u64::MAX);
    assert_eq!(graph.rows[0].offset()?, u64::MAX - ((1 << 34) - 2));
    assert!(graph.order.is_empty());
    Ok(())
}

#[test]
fn linear_returns_leave_outer_and_inner_merge_cursors_distinct() -> Result<()> {
    // Both merges suspend in the middle. The inner suffix supplies the date,
    // the outer suffix the depth, and neither linear row needs its own frame.
    let mut graph = plan(&[vec![1, 2, 3], vec![], vec![4], vec![], vec![5, 6, 7], vec![], vec![8], vec![], vec![]]);
    graph.rows[1].generation = Generation { level: 4, date: 500 };
    graph.rows[3].generation = Generation { level: 20, date: 1 };
    graph.rows[5].generation = Generation { level: 8, date: 10 };
    graph.rows[7].generation = Generation { level: 2, date: 700 };
    PEAK.set(0);
    EDGES.set(0);
    graph.generations()?;
    assert_eq!(EDGES.get(), 8);
    assert_eq!(PEAK.get(), 2 * size_of::<(usize, Generation)>());
    assert!(graph.order.is_empty());
    for (i, level, date) in [(4, 9, 701), (2, 10, 702), (0, 21, 703)] {
        let g = graph.rows[i].generation;
        assert_eq!((g.level, g.date), (level, date));
    }
    Ok(())
}

#[test]
fn a_completed_shared_parent_is_not_an_active_back_edge() -> Result<()> {
    // Row 3 finishes through row 1 before row 2 visits it. Only the last
    // edge distinguishes a second reuse from a return to the active root.
    for last in [1, 0] {
        let mut graph = plan(&[vec![1, 2], vec![3], vec![3, last], vec![]]);
        EDGES.set(0);
        let result = graph.generations();
        assert_eq!(EDGES.get(), 5);
        assert_eq!(graph.rows[3].generation.level, 1);
        assert_eq!(graph.rows[1].generation.level, 2);
        if last == 0 {
            assert_eq!(result.unwrap_err().to_string(), "corrupt data: cycle in commit ancestry");
            assert_eq!(graph.order, [0]);
        } else {
            result?;
            assert!(graph.order.is_empty());
            assert_eq!(graph.rows[2].generation.level, 3);
            assert_eq!(graph.rows[0].generation.level, 4);
            assert_eq!(graph.rows[0].generation.date, 96);
        }
    }
    Ok(())
}

#[test]
fn disconnected_walks_finish_each_unseen_row_once() -> Result<()> {
    // Row 2 returns through a linear child before row 0 reuses it. The
    // second tip shares that child; the last row is independent.
    let mut graph = plan(&[vec![1, 2], vec![2], vec![], vec![1, 4], vec![], vec![]]);
    graph.rows[4].generation = Generation { level: 7, date: 800 };
    EDGES.set(0);
    graph.generations()?;
    assert_eq!(EDGES.get(), 5);
    assert_eq!(STEPS.get(), 5 + 2); // Five completions and two descents.
    assert!(graph.order.is_empty());
    let expected = [(3, 64), (2, 63), (1, 62), (8, 801), (7, 800), (1, 54)];
    for (row, pair) in graph.rows.iter().zip(expected) {
        assert_eq!((row.generation.level, row.generation.date), pair);
    }
    EDGES.set(0);
    graph.generations()?;
    assert_eq!((EDGES.get(), STEPS.get()), (0, 0));
    Ok(())
}

#[test]
fn completed_rows_match_their_final_parents_across_nested_returns() -> Result<()> {
    // The outer depth comes from a saved prefix, the date from the inner
    // linear descent. A later tip reuses both merges in reverse order.
    let parents = [vec![1, 2, 3], vec![], vec![4, 5, 6], vec![6], vec![], vec![7], vec![], vec![], vec![2, 0]];
    let mut graph = plan(&parents);
    graph.rows[1].generation = Generation { level: MAX_LEVEL - 1, date: 10 };
    graph.rows[4].time = 500;
    graph.rows[7].time = 900;
    graph.rows[8].time = 1_000;
    graph.generations()?;
    for (i, slots) in parents.iter().enumerate() {
        let row = &graph.rows[i];
        let g = row.generation;
        if i == 1 {
            assert_eq!((g.level, g.date), (MAX_LEVEL - 1, 10));
            continue;
        }
        let values = slots.iter().map(|&p| graph.rows[p as usize].generation);
        let depth = values.clone().map(|p| p.level).max().unwrap_or(0);
        let date = values.map(|p| p.date).max().unwrap_or(0);
        assert_eq!(g.level, (depth + 1).min(MAX_LEVEL), "row {i}");
        assert_eq!(g.date, row.time.max(date + 1), "row {i}");
    }
    Ok(())
}

#[test]
fn only_precompleted_rows_can_carry_a_self_edge_past_generation() -> Result<()> {
    for (last, supplied) in [(2, false), (0, false), (0, true)] {
        let mut graph = plan(&[vec![1, 2, last], vec![], vec![]]);
        for (row, byte) in graph.rows.iter_mut().zip([3, 1, 2]) {
            row.id = Id::from_bytes(&[byte; 20]).expect("SHA-1 width");
        }
        if supplied {
            graph.rows[0].generation = Generation { level: 2, date: 100 };
        }
        let generated = graph.generations();
        if last == 0 && !supplied {
            assert_eq!(generated.unwrap_err().to_string(), "corrupt data: cycle in commit ancestry");
            continue;
        }
        generated?;
        graph.sort_positions()?;
        assert_eq!(graph.order, [1, 2, 0]);
        let image = graph.encode(true, None)?;
        let parsed = super::Graph::<Sha1>::parse(image.bytes);
        assert_eq!(parsed.is_some(), last != 0);
    }
    Ok(())
}

#[test]
fn invalid_parent_cycles_and_date_overflow_still_fail() {
    for parents in [vec![vec![0]], vec![vec![1, 2], vec![], vec![3], vec![1, 0]]] {
        assert_eq!(plan(&parents).generations().unwrap_err().to_string(), "corrupt data: cycle in commit ancestry");
    }
    assert!(plan(&[vec![1]]).generations().is_err());
    let mut graph = plan(&[vec![1], vec![]]);
    graph.rows[1].generation = Generation { level: MAX_LEVEL, date: u64::MAX };
    assert!(graph.generations().is_err());
}
