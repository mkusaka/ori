//! Lock down exact patch matches first. For the remainder, assigning an
//! old patch to a new one saves the cost of creating the latter from scratch.
use super::Patch;
use fori_core::{Error, Result};
use fori_diff::text::{Unified, Workspace};
use std::collections::{HashMap, VecDeque};

fn invalid() -> Error {
    Error::invalid("invalid patch correspondence")
}
fn get<T>(a: &[T], i: usize) -> Result<&T> {
    a.get(i).ok_or_else(invalid)
}
fn put<T>(a: &mut [T], i: usize) -> Result<&mut T> {
    a.get_mut(i).ok_or_else(invalid)
}

// Rectangular shortest augmenting paths. Slot zero is the root of each
// search, and each old patch has its own additional deletion column.
fn assign(cost: &[Vec<i64>], cols: usize) -> Result<Vec<usize>> {
    let mut row_price = vec![0i64; cost.len() + 1];
    let mut col_price = vec![0i64; cols + 1];
    let mut owner = vec![0usize; cols + 1];
    let mut via = vec![0usize; cols + 1];
    let mut distances = vec![0i64; cols + 1];
    let mut seen = vec![false; cols + 1];
    for start in 1..=cost.len() {
        *put(&mut owner, 0)? = start;
        distances.fill(i64::MAX);
        seen.fill(false);
        let mut current = 0;
        loop {
            *put(&mut seen, current)? = true;
            let row = *get(&owner, current)?;
            let prices = get(cost, row.checked_sub(1).ok_or_else(invalid)?)?;
            let mut best = i64::MAX;
            let mut next = 0;
            for (j, &price) in prices.iter().enumerate() {
                let column = j + 1;
                if *get(&seen, column)? {
                    continue;
                }
                let reduced = price - get(&row_price, row)? - get(&col_price, column)?;
                let distance = put(&mut distances, column)?;
                if reduced < *distance {
                    *distance = reduced;
                    *put(&mut via, column)? = current;
                }
                if *distance < best {
                    best = *distance;
                    next = column;
                }
            }
            if next == 0 {
                return Err(invalid());
            }
            for (j, &visited) in seen.iter().enumerate() {
                if visited {
                    *put(&mut row_price, *get(&owner, j)?)? += best;
                    *put(&mut col_price, j)? -= best;
                } else {
                    *put(&mut distances, j)? -= best;
                }
            }
            current = next;
            if *get(&owner, current)? == 0 {
                break;
            }
        }
        while current != 0 {
            let previous = *get(&via, current)?;
            let row = *get(&owner, previous)?;
            *put(&mut owner, current)? = row;
            current = previous;
        }
    }
    Ok(owner)
}

/// range-diff.c `find_exact_matches`. Which of several equal patches is taken
/// follows Git's hash table: the last added, but every resize turns the order
/// of a chain around (hashmap.c; 64 slots, grown and shrunk fourfold at 80%).
fn exact(left: &[Patch], right: &mut [Patch]) {
    let mut chains = HashMap::<&[u8], VecDeque<usize>>::new();
    let (mut slots, mut count, mut turned) = (64usize, 0usize, false);
    for (n, patch) in left.iter().enumerate() {
        let chain = chains.entry(patch.diff()).or_default();
        if turned {
            chain.push_front(n)
        } else {
            chain.push_back(n)
        }
        count += 1;
        if count > slots * 80 / 100 {
            slots *= 4;
            turned = !turned;
        }
    }
    for patch in right.iter_mut() {
        let Some(chain) = chains.get_mut(patch.diff()) else { continue };
        patch.pair = if turned { chain.pop_front() } else { chain.pop_back() };
        if patch.pair.is_some() {
            count -= 1;
            if slots > 64 && count < slots * 80 / 100 / 5 {
                slots /= 4;
                turned = !turned;
            }
        }
    }
}

pub(super) fn pair(left: &mut [Patch], right: &mut [Patch], factor: usize) -> Result<()> {
    exact(left, right);
    for (j, patch) in right.iter().enumerate() {
        if let Some(i) = patch.pair {
            put(left, i)?.pair = Some(j);
        }
    }
    let missing =
        |list: &[Patch]| list.iter().enumerate().filter_map(|(i, p)| p.pair.is_none().then_some(i)).collect::<Vec<_>>();
    let a = missing(left);
    let b = missing(right);
    if a.is_empty() || b.is_empty() {
        return Ok(());
    }
    // Bound both quadratic storage and cubic work; prices are at most i32::MAX.
    let cols = a.len().saturating_add(b.len());
    if cols > 1024 {
        return Err(Error::unsupported("large range-diff assignment"));
    }
    let creation = |p: &Patch| (p.lines.saturating_mul(factor) / 100).min(i32::MAX as usize) as i64;
    let mut workspace = Workspace::default();
    let mut scratch = Vec::new();
    let mut costs = Vec::with_capacity(a.len());
    let mut opts = Unified::default();
    opts.diff.indent_heuristic = false;
    for &i in &a {
        let old = get(left, i)?;
        let mut prices = Vec::with_capacity(cols);
        for &j in &b {
            let new = get(right, j)?;
            scratch.clear();
            workspace.unified(old.diff(), new.diff(), opts, &mut scratch)?;
            let changed = scratch.iter().filter(|&&c| c == b'\n').count().min(i32::MAX as usize) as i64;
            prices.push(changed - creation(new));
        }
        prices.resize(cols, creation(old));
        costs.push(prices);
    }
    let owners = assign(&costs, cols)?;
    for (&j, &row) in b.iter().zip(owners.iter().skip(1)) {
        if let Some(index) = row.checked_sub(1) {
            let i = *get(&a, index)?;
            put(left, i)?.pair = Some(j);
            put(right, j)?.pair = Some(i);
        }
    }
    Ok(())
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn global_minimum() -> Result<()> {
        let rows = [vec![-4, -3, 2, 2], vec![-9, 3, 1, 1]];
        assert_eq!(assign(&rows, 4)?.get(1..3), Some([2, 1].as_slice()));
        Ok(())
    }
}
