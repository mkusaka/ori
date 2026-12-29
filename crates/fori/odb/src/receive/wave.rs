//! Balance a ready wave by decoded bytes, retaining the original order
//! for resolving duplicate IDs. A worker processes just one delta at a
//! time, so charge its largest base + instructions + result combination.
use super::Result;

pub(super) fn ranges(
    ready: &[usize],
    workers: usize,
    limit: usize,
    cost: impl Fn(usize) -> Result<usize>,
) -> Result<Vec<&[usize]>> {
    let mut work = 0usize;
    let mut largest = 1;
    if workers < 2 || ready.len() < 2 {
        return Ok(Vec::new());
    }
    for &key in ready {
        let bytes = cost(key)?;
        if bytes >= limit {
            return Ok(Vec::new());
        }
        work = work.saturating_add(bytes);
        largest = largest.max(bytes);
    }
    let jobs = workers.min(ready.len()).min(work.div_ceil(2 << 20));
    let n = fori_core::threads(jobs);
    if n < 2 {
        return Ok(Vec::new());
    }
    split(ready, n, limit, work.div_ceil(n), largest, cost)
}

fn split(
    mut rest: &[usize],
    n: usize,
    limit: usize,
    target: usize,
    largest: usize,
    cost: impl Fn(usize) -> Result<usize>,
) -> Result<Vec<&[usize]>> {
    let ready = rest;
    let mut chunks = Vec::with_capacity(n);
    let mut left = limit;
    while !rest.is_empty() {
        let (mut peak, mut total, mut count) = (1, 0usize, 0);
        for &key in rest {
            let bytes = cost(key)?;
            peak = peak.max(bytes);
            total = total.saturating_add(bytes);
            count += 1;
            if total >= target && chunks.len() + 1 < n {
                break;
            }
        }
        let Some(remaining) = left.checked_sub(peak) else {
            // Uneven ranges still exceed the budget. Fall back to equal
            // counts and the conservative global peak per worker.
            chunks.clear();
            let safe = n.min(limit / largest);
            if safe > 1 {
                chunks.extend(ready.chunks(ready.len().div_ceil(safe)));
            }
            return Ok(chunks);
        };
        left = remaining;
        let (chunk, tail) = rest.split_at(count);
        chunks.push(chunk);
        rest = tail;
    }
    Ok(chunks)
}

#[test]
fn wave_order_and_budget() -> Result<()> {
    let bytes = [5, 2, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1];
    let weighted = split(&bytes, 4, 9, 5, 5, Ok)?;
    assert_eq!(weighted.len(), 4);
    for n in 2..=8 {
        for limit in 1..=32 {
            let parts = split(&bytes, n, limit, 17usize.div_ceil(n), 5, Ok)?;
            assert!(parts.len() <= n);
            if !parts.is_empty() {
                assert_eq!(parts.concat(), bytes);
                assert!(parts.iter().map(|c| c.iter().copied().max().unwrap_or_default()).sum::<usize>() <= limit);
            }
        }
    }
    assert!(ranges(&[1, usize::MAX, 1], 8, 8 << 20, Ok)?.is_empty());
    Ok(())
}
