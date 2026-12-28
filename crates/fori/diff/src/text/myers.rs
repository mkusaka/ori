//! Bidirectional Myers search, with Git xdiff/xdiffi.c's traversal order,
//! snake tests and cost ceiling. All coordinates are internal line indices.
use super::Side;
use std::ops::Range;

#[derive(Default)]
pub(super) struct Search {
    counts: Vec<(usize, usize)>,
    old: Vec<Record>,
    new: Vec<Record>,
    forward: Front,
    backward: Front,
    pending: Vec<Region>,
}
#[derive(Clone, Copy)]
struct Record {
    line: usize,
    id: usize,
}
struct Region {
    a: Range<usize>,
    b: Range<usize>,
    minimal: bool,
}
struct Split {
    x: usize,
    y: usize,
    left: bool,
    right: bool,
}

fn ceiling(n: usize) -> usize {
    1 << (usize::BITS - n.leading_zeros()).div_ceil(2)
}

// xprepare.c: count frequent lines twice at the center, once in each
// direction. A run needs unmatched lines on both sides to qualify.
fn surrounded(before: impl Iterator<Item = usize>, after: impl Iterator<Item = usize>, limit: usize) -> bool {
    fn run(items: impl Iterator<Item = usize>, limit: usize) -> (usize, usize) {
        let (mut absent, mut common) = (0, 1);
        for n in items.take(100) {
            if n == 0 {
                absent += 1;
            } else if n >= limit {
                common += 1;
            } else {
                break;
            }
        }
        (absent, common)
    }
    let (a, b) = run(before, limit);
    if a == 0 {
        return false;
    }
    let (c, d) = run(after, limit);
    c != 0 && 3 * (b + d) < a + c
}

fn filter(side: &mut Side, range: Range<usize>, freq: impl Fn(usize) -> usize, limit: usize, out: &mut Vec<Record>) {
    out.clear();
    let ids = &side.ids[range.clone()];
    for (offset, &id) in ids.iter().enumerate() {
        let n = freq(id);
        let line = range.start + offset;
        if n == 0
            || n >= limit
                && surrounded(
                    ids[..offset].iter().rev().copied().map(&freq),
                    ids[offset + 1..].iter().copied().map(&freq),
                    limit,
                )
        {
            side.changed[line] = true;
        } else {
            out.push(Record { line, id });
        }
    }
}

impl Search {
    #[cfg(test)]
    pub(super) fn storage(&self) -> [(usize, usize); 6] {
        use super::buffer;
        [
            buffer(&self.counts),
            buffer(&self.old),
            buffer(&self.new),
            buffer(&self.forward.values),
            buffer(&self.backward.values),
            buffer(&self.pending),
        ]
    }
    pub(super) fn compare(
        &mut self,
        a: &mut Side,
        b: &mut Side,
        mut x: Range<usize>,
        mut y: Range<usize>,
        minimal: bool,
    ) {
        // Fallback diffs (patience/histogram) count only their own region.
        for &id in &a.ids[x.clone()] {
            self.counts[id].0 += 1;
        }
        for &id in &b.ids[y.clone()] {
            self.counts[id].1 += 1;
        }
        let (all_x, all_y) = (x.clone(), y.clone());
        // Compare whole cache lines of interned IDs before checking the
        // boundary. Keep counts for the full file even when most is equal.
        while x.len().min(y.len()) >= 8 && a.ids[x.start..x.start + 8] == b.ids[y.start..y.start + 8] {
            x.start += 8;
            y.start += 8;
        }
        while !x.is_empty() && !y.is_empty() && a.ids[x.start] == b.ids[y.start] {
            x.start += 1;
            y.start += 1;
        }
        while x.len().min(y.len()) >= 8 && a.ids[x.end - 8..x.end] == b.ids[y.end - 8..y.end] {
            x.end -= 8;
            y.end -= 8;
        }
        while !x.is_empty() && !y.is_empty() && a.ids[x.end - 1] == b.ids[y.end - 1] {
            x.end -= 1;
            y.end -= 1;
        }
        let limit = |n| if minimal { usize::MAX } else { ceiling(n).min(1024) };
        filter(a, x, |i| self.counts[i].1, limit(all_x.len()), &mut self.old);
        filter(b, y, |i| self.counts[i].0, limit(all_y.len()), &mut self.new);
        for &id in a.ids[all_x].iter().chain(&b.ids[all_y]) {
            self.counts[id] = (0, 0);
        }
        self.solve(a, b, minimal);
    }
    pub(super) fn prepare(&mut self, classes: usize) {
        self.counts.resize(classes, (0, 0));
    }
    fn solve(&mut self, a: &mut Side, b: &mut Side, minimal: bool) {
        let size = self.old.len() + self.new.len() + 3;
        let cost = ceiling(size).max(256) as isize;
        self.forward.values.resize(size, 0);
        self.backward.values.resize(size, 0);
        self.pending.push(Region { a: 0..self.old.len(), b: 0..self.new.len(), minimal });
        while let Some(Region { a: mut x, b: mut y, minimal }) = self.pending.pop() {
            while !x.is_empty() && !y.is_empty() && self.old[x.start].id == self.new[y.start].id {
                x.start += 1;
                y.start += 1;
            }
            while !x.is_empty() && !y.is_empty() && self.old[x.end - 1].id == self.new[y.end - 1].id {
                x.end -= 1;
                y.end -= 1;
            }
            if x.is_empty() || y.is_empty() {
                for r in &self.old[x] {
                    a.changed[r.line] = true;
                }
                for r in &self.new[y] {
                    b.changed[r.line] = true;
                }
                continue;
            }
            let cut = split(
                &self.old[x.clone()],
                &self.new[y.clone()],
                &mut self.forward,
                &mut self.backward,
                if minimal { isize::MAX } else { cost },
            );
            let (i, j) = (x.start + cut.x, y.start + cut.y);
            self.pending.push(Region { a: i..x.end, b: j..y.end, minimal: cut.right });
            self.pending.push(Region { a: x.start..i, b: y.start..j, minimal: cut.left });
        }
    }
}

#[derive(Default)]
struct Front {
    values: Vec<isize>,
    lo: isize,
    hi: isize,
    offset: isize,
}
impl Front {
    fn reset(&mut self, x: isize, y: isize, height: isize) {
        self.offset = height + 1;
        self.lo = x - y;
        self.hi = x - y;
        self.set(x - y, x);
    }
    fn set(&mut self, d: isize, x: isize) {
        self.values[(self.offset + d) as usize] = x;
    }
    fn get(&self, d: isize) -> isize {
        self.values[(self.offset + d) as usize]
    }
    fn diagonals(&self) -> impl Iterator<Item = isize> + use<> {
        (self.lo..self.hi + 1).rev().step_by(2)
    }
    fn expand(&mut self, width: isize, height: isize, edge: isize) {
        if self.lo > -height {
            self.lo -= 1;
            self.set(self.lo - 1, edge);
        } else {
            self.lo += 1;
        }
        if self.hi < width {
            self.hi += 1;
            self.set(self.hi + 1, edge);
        } else {
            self.hi -= 1;
        }
    }
    fn contains(&self, d: isize) -> bool {
        (self.lo..=self.hi).contains(&d)
    }
    fn cut(&self, forward: bool, a: &[Record], b: &[Record], cost: Option<isize>) -> Option<(isize, Split)> {
        let (w, h) = (a.len() as isize, b.len() as isize);
        let mut best = None;
        for d in self.diagonals() {
            let x = self.get(d).clamp(0.max(d), w.min(h + d));
            let y = x - d;
            let (dx, dy) = if forward { (x, y) } else { (w - x, h - y) };
            let mut rank = dx + dy;
            if let Some(cost) = cost {
                rank -= (dx - dy).abs();
                if rank <= 4 * cost || dx < 20 || dy < 20 || dx >= w || dy >= h {
                    continue;
                }
                let start = if forward { -20 } else { 0 };
                if !(start..start + 20).all(|i| a[(x + i) as usize].id == b[(y + i) as usize].id) {
                    continue;
                }
            }
            if best.as_ref().is_none_or(|(n, _)| rank > *n) {
                best = Some((rank, Split { x: x as usize, y: y as usize, left: forward, right: !forward }));
            }
        }
        best
    }
}

fn split(a: &[Record], b: &[Record], f: &mut Front, r: &mut Front, limit: isize) -> Split {
    let (w, h) = (a.len() as isize, b.len() as isize);
    let odd = (w - h) & 1 != 0;
    f.reset(0, 0, h);
    r.reset(w, h, h);
    let mut cost = 0;
    loop {
        cost += 1;
        let mut snake = false;
        f.expand(w, h, -1);
        for d in f.diagonals() {
            let start = (f.get(d - 1) + 1).max(f.get(d + 1));
            let mut x = start;
            while x < w && x - d < h && a[x as usize].id == b[(x - d) as usize].id {
                x += 1;
            }
            snake |= x - start > 20;
            f.set(d, x);
            if odd && r.contains(d) && r.get(d) <= x {
                return Split { x: x as usize, y: (x - d) as usize, left: true, right: true };
            }
        }
        r.expand(w, h, isize::MAX);
        for d in r.diagonals() {
            let start = r.get(d - 1).min(r.get(d + 1) - 1);
            let mut x = start;
            while x > 0 && x - d > 0 && a[(x - 1) as usize].id == b[(x - d - 1) as usize].id {
                x -= 1;
            }
            snake |= start - x > 20;
            r.set(d, x);
            if !odd && f.contains(d) && x <= f.get(d) {
                return Split { x: x as usize, y: (x - d) as usize, left: true, right: true };
            }
        }
        if limit == isize::MAX {
            continue;
        }
        if snake
            && cost > 256
            && let Some((_, cut)) = f.cut(true, a, b, Some(cost)).or_else(|| r.cut(false, a, b, Some(cost)))
        {
            return cut;
        }
        if cost >= limit
            && let (Some((u, left)), Some((v, right))) = (f.cut(true, a, b, None), r.cut(false, a, b, None))
        {
            return if u > v { left } else { right };
        }
    }
}
