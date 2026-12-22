//! Linear assignment problem solver. Ported from linear-assignment.c.
//!
//! Based on: Jonker, R., & Volgenant, A. (1987). <i>A shortest augmenting path
//! algorithm for dense and sparse linear assignment problems</i>. Computing,
//! 38(4), 325-340.

// The index loops mirror the C code; `up` deliberately changes while scanning.
#![allow(clippy::needless_range_loop, clippy::mut_range_bound)]

/// The maximum cost a caller may use, so that sums do not overflow.
pub const COST_MAX: i32 = 1 << 16;

/// Computes an assignment of columns -> rows (and vice versa) such that every
/// column is assigned to at most one row (and vice versa) minimizing the
/// overall cost.
///
/// The parameter `cost` is the cost matrix: the cost to assign column j to row
/// i is `cost[j + column_count * i]`.
///
/// The arrays `column2row` and `row2column` will be populated with the
/// respective assignments (-1 for unassigned, which can happen only if
/// `column_count != row_count`). Their lengths give the number of columns and
/// rows.
///
/// As in upstream, fewer columns than rows is not usable in practice: the C
/// code reads out of bounds or loops forever for such input, and this port
/// panics or loops. The only upstream caller passes a square matrix.
pub fn compute_assignment(cost: &[i32], column2row: &mut [i32], row2column: &mut [i32]) {
    let column_count = column2row.len();
    let row_count = row2column.len();
    let cost = |column: usize, row: usize| cost[column + column_count * row];

    if column_count < 2 {
        column2row.fill(0);
        row2column.fill(0);
        return;
    }

    column2row.fill(-1);
    row2column.fill(-1);
    let mut v = vec![0i32; column_count];

    // column reduction
    for j in (0..column_count).rev() {
        let mut i1 = 0;
        for i in 1..row_count {
            if cost(j, i1) > cost(j, i) {
                i1 = i;
            }
        }
        v[j] = cost(j, i1);
        if row2column[i1] == -1 {
            // row i1 unassigned
            row2column[i1] = j as i32;
            column2row[j] = i1 as i32;
        } else {
            if row2column[i1] >= 0 {
                row2column[i1] = -2 - row2column[i1];
            }
            column2row[j] = -1;
        }
    }

    // reduction transfer
    let mut free_row = vec![0usize; row_count];
    let mut free_count = 0;
    for i in 0..row_count {
        let j1 = row2column[i];
        if j1 == -1 {
            free_row[free_count] = i;
            free_count += 1;
        } else if j1 < -1 {
            row2column[i] = -2 - j1;
        } else {
            let j1 = j1 as usize;
            let other = usize::from(j1 == 0);
            let mut min = cost(other, i) - v[other];
            for j in 1..column_count {
                if j != j1 {
                    min = min.min(cost(j, i) - v[j]);
                }
            }
            v[j1] -= min;
        }
    }

    if free_count == row_count.saturating_sub(column_count) {
        return;
    }

    // augmenting row reduction
    for _phase in 0..2 {
        let mut k = 0;
        let saved_free_count = free_count;
        free_count = 0;
        while k < saved_free_count {
            let i = free_row[k];
            k += 1;
            let mut j1 = 0;
            let mut u1 = cost(j1, i) - v[j1];
            let mut second = None;
            let mut u2 = i32::MAX;
            for j in 1..column_count {
                let c = cost(j, i) - v[j];
                if u2 > c {
                    if u1 < c {
                        u2 = c;
                        second = Some(j);
                    } else {
                        u2 = u1;
                        u1 = c;
                        second = Some(j1);
                        j1 = j;
                    }
                }
            }
            let j2 = second.unwrap_or_else(|| {
                u2 = u1;
                j1
            });

            let mut i0 = column2row[j1];
            if u1 < u2 {
                v[j1] -= u2 - u1;
            } else if i0 >= 0 {
                j1 = j2;
                i0 = column2row[j1];
            }

            if i0 >= 0 {
                if u1 < u2 {
                    k -= 1;
                    free_row[k] = i0 as usize;
                } else {
                    free_row[free_count] = i0 as usize;
                    free_count += 1;
                }
            }
            row2column[i] = j1 as i32;
            column2row[j1] = i as i32;
        }
    }

    // augmentation
    let mut d = vec![0i32; column_count];
    let mut pred = vec![0usize; column_count];
    let mut col = vec![0usize; column_count];
    for &i1 in &free_row[..free_count] {
        let (mut low, mut up) = (0, 0);
        for j in 0..column_count {
            d[j] = cost(j, i1) - v[j];
            pred[j] = i1;
            col[j] = j;
        }

        let mut j: i32 = -1;
        let mut last;
        let mut min;
        'update: loop {
            last = low;
            min = d[col[up]];
            up += 1;
            for k in up..column_count {
                let jk = col[k];
                j = jk as i32;
                let c = d[jk];
                if c <= min {
                    if c < min {
                        up = low;
                        min = c;
                    }
                    col[k] = col[up];
                    col[up] = jk;
                    up += 1;
                }
            }
            // As upstream does, this leaves `j` at the last scanned column.
            if col[low..up].iter().any(|&c| column2row[c] == -1) {
                break 'update;
            }

            // scan a row
            loop {
                let j1 = col[low];
                low += 1;
                let i = column2row[j1] as usize;
                let u1 = cost(j1, i) - v[j1] - min;
                for k in up..column_count {
                    let jk = col[k];
                    j = jk as i32;
                    let c = cost(jk, i) - v[jk] - u1;
                    if c < d[jk] {
                        d[jk] = c;
                        pred[jk] = i;
                        if c == min {
                            if column2row[jk] == -1 {
                                break 'update;
                            }
                            col[k] = col[up];
                            col[up] = jk;
                            up += 1;
                        }
                    }
                }
                if low == up {
                    break;
                }
            }
        }

        // updating of the column pieces
        for &j1 in &col[..last] {
            v[j1] += d[j1] - min;
        }

        // augmentation
        loop {
            if j < 0 {
                BUG!("negative j: {}", j);
            }
            let i = pred[j as usize];
            column2row[j as usize] = i as i32;
            std::mem::swap(&mut j, &mut row2column[i]);
            if i == i1 {
                break;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn solve(columns: usize, rows: usize, cost: &[i32]) -> (Vec<i32>, Vec<i32>) {
        let (mut a, mut b) = (vec![0; columns], vec![0; rows]);
        compute_assignment(cost, &mut a, &mut b);
        (a, b)
    }

    #[test]
    fn small_problems() {
        assert_eq!(solve(1, 1, &[7]), (vec![0], vec![0]));
        assert_eq!(solve(2, 2, &[1, 5, 5, 1]), (vec![0, 1], vec![0, 1]));
        assert_eq!(solve(2, 2, &[5, 1, 1, 5]), (vec![1, 0], vec![1, 0]));
        assert_eq!(solve(3, 3, &[4, 1, 3, 2, 0, 5, 3, 2, 2]), (vec![1, 0, 2], vec![1, 0, 2]));
    }
}
