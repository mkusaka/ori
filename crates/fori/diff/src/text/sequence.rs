//! Region selection for patience and histogram (Git xpatience.c and
//! xhistogram.c). They share a dense occurrence index and a work stack.
use super::{Algorithm, Options, Side, myers::Search};
use std::ops::Range;

type Region = (Range<usize>, Range<usize>);
#[derive(Default, Copy, Clone)]
struct Occurrences {
    first: usize,
    count: usize,
    second: usize,
    matches: usize,
}
#[derive(Default)]
pub(super) struct Sequences {
    index: Vec<Occurrences>,
    link: Vec<usize>,
    tails: Vec<usize>,
    pending: Vec<Region>,
}
impl Sequences {
    #[cfg(test)]
    pub(super) fn storage(&self) -> [(usize, usize); 4] {
        use super::buffer;
        [buffer(&self.index), buffer(&self.link), buffer(&self.tails), buffer(&self.pending)]
    }
    pub(super) fn compare(
        &mut self,
        a: &mut Side,
        b: &mut Side,
        new: &[u8],
        classes: usize,
        options: Options<'_>,
        search: &mut Search,
    ) {
        self.index.resize(classes, Occurrences::default());
        self.link.resize(a.ids.len(), 0);
        self.pending.push((0..a.ids.len(), 0..b.ids.len()));
        while let Some((x, y)) = self.pending.pop() {
            if x.is_empty() || y.is_empty() {
                a.changed[x].fill(true);
                b.changed[y].fill(true);
                continue;
            }
            for i in x.clone().rev() {
                let slot = &mut self.index[a.ids[i]];
                self.link[i] = if slot.count == 0 { x.end } else { slot.first };
                slot.first = i;
                slot.count += 1;
            }
            let fallback = if let Algorithm::Patience(anchors) = options.algorithm {
                for j in y.clone() {
                    let slot = &mut self.index[b.ids[j]];
                    slot.matches += 1;
                    slot.second = j;
                }
                self.patience(a, b, new, anchors, (x.clone(), y.clone()))
            } else {
                self.histogram(a, b, x.clone(), y.clone())
            };
            for &id in a.ids[x.clone()].iter().chain(&b.ids[y.clone()]) {
                self.index[id] = Occurrences::default();
            }
            if fallback {
                search.compare(a, b, x, y, options.minimal);
            }
        }
    }
    fn patience(&mut self, a: &Side, b: &Side, new: &[u8], anchors: &[&[u8]], (x, y): Region) -> bool {
        self.tails.clear();
        let mut fixed = 0;
        let target = |i: usize| self.index[a.ids[i]].second;
        for i in x.clone() {
            let slot = self.index[a.ids[i]];
            if slot.count != 1 || slot.matches != 1 {
                continue;
            }
            let j = slot.second;
            let pos = self.tails.partition_point(|&k| target(k) < j);
            if pos < fixed {
                continue;
            }
            self.link[i] = if pos == 0 { x.end } else { self.tails[pos - 1] };
            if pos == self.tails.len() {
                self.tails.push(i);
            } else {
                self.tails[pos] = i;
            }
            if anchors.iter().any(|prefix| b.line(new, j).starts_with(prefix)) {
                fixed = pos + 1;
                self.tails.truncate(fixed);
            }
        }
        let Some(mut cursor) = self.tails.last().copied() else {
            return true;
        };
        // Reconstruct in reverse so the work stack processes the leftmost gap first.
        let (mut end_a, mut end_b) = (x.end, y.end);
        loop {
            let (mut i, mut j) = (cursor + 1, target(cursor) + 1);
            while i < end_a && j < end_b && a.ids[i] == b.ids[j] {
                i += 1;
                j += 1;
            }
            if i < end_a || j < end_b {
                self.pending.push((i..end_a, j..end_b));
            }
            (end_a, end_b) = (cursor, target(cursor));
            cursor = self.link[cursor];
            let (left, right) = if cursor == x.end { (x.start, y.start) } else { (cursor + 1, target(cursor) + 1) };
            while end_a > left && end_b > right && a.ids[end_a - 1] == b.ids[end_b - 1] {
                end_a -= 1;
                end_b -= 1;
            }
            if cursor == x.end {
                break;
            }
        }
        let (mut i, mut j) = (x.start, y.start);
        while i < end_a && j < end_b && a.ids[i] == b.ids[j] {
            i += 1;
            j += 1;
        }
        if i < end_a || j < end_b {
            self.pending.push((i..end_a, j..end_b));
        }
        false
    }
    fn histogram(&mut self, a: &mut Side, b: &mut Side, x: Range<usize>, y: Range<usize>) -> bool {
        let mut best = (0..0, 0..0);
        let mut rarity = 65;
        let mut common = false;
        let mut j = y.start;
        while j < y.end {
            let slot = self.index[b.ids[j]];
            let mut next = j + 1;
            if slot.count > 0 {
                common = true;
            }
            if slot.count > 0 && slot.count <= rarity {
                let mut i = slot.first;
                while i < x.end {
                    let (mut l, mut r) = (i..i + 1, j..j + 1);
                    while l.start > x.start && r.start > y.start && a.ids[l.start - 1] == b.ids[r.start - 1] {
                        l.start -= 1;
                        r.start -= 1;
                    }
                    while l.end < x.end && r.end < y.end && a.ids[l.end] == b.ids[r.end] {
                        l.end += 1;
                        r.end += 1;
                    }
                    next = next.max(r.end);
                    while i < l.end {
                        i = self.link[i];
                    }
                    let count = a.ids[l.clone()].iter().fold(slot.count, |n, &id| n.min(self.index[id].count));
                    if count < rarity || l.len() > best.0.len().max(1) {
                        best = (l, r);
                        rarity = count;
                    }
                }
            }
            j = next;
        }
        if !common {
            a.changed[x].fill(true);
            b.changed[y].fill(true);
            return false;
        }
        if rarity > 64 {
            return true;
        }
        self.pending.push((best.0.end..x.end, best.1.end..y.end));
        self.pending.push((x.start..best.0.start, y.start..best.1.start));
        false
    }
}
