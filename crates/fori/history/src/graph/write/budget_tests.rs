use super::{Generation, HashKind, Id, Plan, Row};
use fori_core::{Sha1, Sha256};

thread_local! {
    static PEAK: std::cell::Cell<(usize, usize)> = const { std::cell::Cell::new((0, 0)) };
}

pub(super) fn observe<T>(rows: &Vec<T>) {
    let live = std::mem::size_of_val(rows.as_slice());
    let reserved = rows.capacity() * size_of::<T>();
    PEAK.set(PEAK.get().max((live, reserved)));
}

fn plan<H: HashKind>(count: u32) -> Plan<'static, H> {
    let start = 1000;
    let mut rows = Vec::new();
    for rank in 0..count {
        let mut raw = H::Bytes::default();
        raw.as_mut().last_chunk_mut::<4>().expect("hash width").copy_from_slice(&rank.to_be_bytes());
        rows.push(Row {
            id: Id::from_bytes(raw.as_ref()).expect("id"),
            position: start + rank,
            tree: Id::null(),
            parents: 0..0,
            generation: Generation { level: 1 + rank % 3, date: 50 + u64::from(rank % 5) },
            time: u64::from(rank % 2),
        });
    }
    let mut seed = 31u32;
    for i in 1..rows.len() {
        seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
        rows.swap(i, seed as usize % (i + 1));
    }
    let mut order: Vec<_> = (0..rows.len()).collect();
    order.sort_unstable_by_key(|&i| rows[i].id);
    Plan { base: None, start: start as usize, rows, order, edges: Vec::new() }
}

#[test]
fn small_filter_limits_bound_selection_storage() {
    fn check<H: HashKind>() {
        let plan = plan::<H>(513);
        for limit in [7, 1, 63, 64, 65, 256, 512] {
            PEAK.set((0, 0));
            let mut probes = 0;
            let cutoff = plan.filter_cutoff(limit, true, |_| {
                probes += 1;
                true
            });
            assert!(cutoff.is_some());
            assert_eq!(probes, 513);
            let (live, reserved) = PEAK.get();
            eprintln!("{} limit {limit}: 513 candidates, {live} live, {reserved} reserved bytes", H::FORMAT.name());
            let bound = 2 * (limit + 1) * size_of::<usize>();
            assert!(live <= bound);
            assert!(reserved <= 2 * bound);
        }
    }
    check::<Sha1>();
    check::<Sha256>();
}

#[test]
fn zero_and_unlimited_budgets_need_no_eligibility_pass() {
    let plan = plan::<Sha1>(17);
    for limit in [0, 17, 18, usize::MAX] {
        let cutoff = plan.filter_cutoff(limit, false, |_| panic!("unnecessary prior graph probe"));
        assert_eq!(cutoff.is_some(), limit == 0);
    }
}

#[test]
fn first_skipped_key_matches_a_full_sort_with_cached_rows_and_ties() {
    fn check<H: HashKind>() {
        for count in [0, 1, 2, 9, 31, 101] {
            let plan = plan::<H>(count);
            for corrected in [false, true] {
                for stride in [1, 2, 7, 127] {
                    let needs = |id: Id<H>| id.as_bytes().last().is_some_and(|b| b % stride != 0);
                    let mut expected: Vec<_> = plan.rows.iter().filter(|r| needs(r.id)).collect();
                    expected.sort_unstable_by_key(|r| {
                        let generation = if corrected { r.generation.date } else { u64::from(r.generation.level) };
                        (generation, r.time, r.id)
                    });
                    for limit in 0..=count as usize + 1 {
                        let cutoff = plan.filter_cutoff(limit, corrected, needs);
                        let mut actual: Vec<_> = plan
                            .rows
                            .iter()
                            .filter(|r| needs(r.id) && cutoff.is_none_or(|key| r.priority(corrected) < key))
                            .map(|r| r.id)
                            .collect();
                        actual.sort_unstable();
                        let mut wanted: Vec<_> = expected.iter().take(limit).map(|r| r.id).collect();
                        wanted.sort_unstable();
                        assert_eq!(actual, wanted, "count={count} limit={limit} stride={stride}");
                    }
                }
            }
        }
    }
    check::<Sha1>();
    check::<Sha256>();
}
