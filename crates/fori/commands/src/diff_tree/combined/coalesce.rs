//! A shared deleted line appears once, with both parent markers. Greedy
//! matching loses the longest common subsequence when a line is repeated.
use super::Row;
use fori_diff::text::Whitespace;

#[derive(Default)]
pub(super) struct Alignment {
    // LCS length and the column where its traceback crosses the middle row.
    cells: Vec<(usize, usize)>,
}

type Lost<'a> = (usize, Row<'a>);

impl Alignment {
    fn crossing(&mut self, a: &[Lost<'_>], b: &[Lost<'_>], ws: Whitespace) -> usize {
        self.cells.clear();
        self.cells.resize(b.len(), (0, 0));
        for (i, (_, x)) in a.iter().enumerate() {
            if i == a.len() / 2 {
                for (j, cell) in self.cells.iter_mut().enumerate() {
                    cell.1 = j + 1;
                }
            }
            let mut diagonal = (0, 0);
            let mut left = (0, 0);
            for (cell, (_, y)) in self.cells.iter_mut().zip(b) {
                let above = *cell;
                // Traceback consumes the second parent on ties, keeping
                // unmatched first-parent lines first in forward order.
                left = if ws.equivalent(x.text, y.text) {
                    (diagonal.0 + 1, diagonal.1)
                } else if left.0 >= above.0 {
                    left
                } else {
                    above
                };
                *cell = left;
                diagonal = above;
            }
        }
        self.cells.last().map_or(0, |cell| cell.1)
    }

    pub(super) fn append<'a>(&mut self, a: &[Lost<'a>], b: &[Lost<'a>], ws: Whitespace, out: &mut Vec<Row<'a>>) {
        // Equal tails are always paired by traceback, including the common
        // case where both parents lost the entire same block.
        let shared =
            a.iter().rev().zip(b.iter().rev()).take_while(|((_, x), (_, y))| ws.equivalent(x.text, y.text)).count();
        let (a, suffix) = a.split_at(a.len() - shared);
        let (b, matched) = b.split_at(b.len() - shared);
        match a {
            [] => out.extend(b.iter().map(|(_, r)| *r)),
            _ if b.is_empty() => out.extend(a.iter().map(|(_, r)| *r)),
            [(_, x)] => {
                if let Some(j) = b.iter().rposition(|(_, y)| ws.equivalent(x.text, y.text)) {
                    out.extend(
                        b.iter()
                            .enumerate()
                            .map(|(k, (_, r))| if j == k { Row { mask: x.mask | r.mask, ..*x } } else { *r }),
                    );
                } else {
                    out.push(*x);
                    out.extend(b.iter().map(|(_, r)| *r));
                }
            }
            _ => {
                // Halving a bounds recursion by the number of bits in usize.
                let (before, after) = b.split_at(self.crossing(a, b, ws));
                let (left, right) = a.split_at(a.len() / 2);
                self.append(left, before, ws, out);
                self.append(right, after, ws, out);
            }
        }
        out.extend(suffix.iter().zip(matched).map(|((_, x), (_, y))| Row { mask: x.mask | y.mask, ..*x }));
    }
}
