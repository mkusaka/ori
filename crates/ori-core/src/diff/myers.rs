//! Line matching for the default ("myers") and "minimal" algorithms, plus the
//! change-group slider every algorithm's result goes through.
//!
//! The matcher is the linear-space divide-and-conquer from Myers' 1986 paper
//! ("An O(ND) Difference Algorithm and Its Variations", section 4b). Its tie
//! breaks, the line filtering in front of it and the cost cutoff below were
//! derived by comparing results with the reference implementation, so that
//! equally short edit scripts are resolved the same way.

/// Per-line "changed" marks for both sides of a diff.
pub(super) struct Flags {
    pub old: Vec<bool>,
    pub new: Vec<bool>,
}

/// Edit distance after which the search stops looking for the optimal middle
/// snake and splits at the furthest-reaching path instead.
const MAX_COST: isize = 256;
/// Lines inspected on each side of a frequent line to decide whether it sits
/// in a run of lines that cannot match.
const FREQUENT_RUN_WINDOW: usize = 100;

/// Mark changed lines between `a` and `b`, which hold one equivalence class id
/// per line.
pub(super) fn diff(a: &[u32], b: &[u32], minimal: bool) -> Flags {
    let prefix = a.iter().zip(b).take_while(|(x, y)| x == y).count();
    let suffix = a[prefix..]
        .iter()
        .rev()
        .zip(b[prefix..].iter().rev())
        .take_while(|(x, y)| x == y)
        .count();
    let a_mid = prefix..a.len() - suffix;
    let b_mid = prefix..b.len() - suffix;
    let classes = a.iter().chain(b).max().map_or(0, |max| *max as usize + 1);
    let mut in_a = vec![0usize; classes];
    let mut in_b = vec![0usize; classes];
    for &line in a {
        in_a[line as usize] += 1;
    }
    for &line in b {
        in_b[line as usize] += 1;
    }
    let keep_a = searched_lines(a, a_mid.clone(), &in_b, minimal);
    let keep_b = searched_lines(b, b_mid.clone(), &in_a, minimal);
    let mut flags = Flags {
        old: vec![false; a.len()],
        new: vec![false; b.len()],
    };
    flags.old[a_mid].fill(true);
    flags.new[b_mid].fill(true);
    let search_a: Vec<u32> = keep_a.iter().map(|&i| a[i]).collect();
    let search_b: Vec<u32> = keep_b.iter().map(|&i| b[i]).collect();
    let found = Search::new(&search_a, &search_b, minimal).run();
    for (changed, &i) in found.old.into_iter().zip(&keep_a) {
        flags.old[i] = changed;
    }
    for (changed, &i) in found.new.into_iter().zip(&keep_b) {
        flags.new[i] = changed;
    }
    flags
}

/// Indexes of `lines[range]` that take part in the search. A line with no
/// counterpart in the other file never can. Unless the diff must be minimal,
/// neither can a line repeated often in the other file when it sits inside a
/// run made mostly of unmatched lines.
fn searched_lines(
    lines: &[u32],
    range: std::ops::Range<usize>,
    other_counts: &[usize],
    minimal: bool,
) -> Vec<usize> {
    #[derive(Clone, Copy, PartialEq)]
    enum Kind {
        Unmatched,
        Normal,
        Frequent,
    }
    if range.is_empty() {
        return Vec::new();
    }
    let frequent_at = 2usize << (lines.len().ilog2() / 2);
    let kinds: Vec<Kind> = lines[range.clone()]
        .iter()
        .map(|&line| match other_counts[line as usize] {
            0 => Kind::Unmatched,
            count if !minimal && count >= frequent_at => Kind::Frequent,
            _ => Kind::Normal,
        })
        .collect();
    let surrounded_by_unmatched = |i: usize| {
        let (mut unmatched_before, mut unmatched_after) = (0, 0);
        // The frequent line itself counts once on each side.
        let mut frequent = 2;
        for &kind in kinds[i.saturating_sub(FREQUENT_RUN_WINDOW)..i].iter().rev() {
            match kind {
                Kind::Unmatched => unmatched_before += 1,
                Kind::Frequent => frequent += 1,
                Kind::Normal => break,
            }
        }
        if unmatched_before == 0 {
            return false;
        }
        for &kind in &kinds[i + 1..(i + 1 + FREQUENT_RUN_WINDOW).min(kinds.len())] {
            match kind {
                Kind::Unmatched => unmatched_after += 1,
                Kind::Frequent => frequent += 1,
                Kind::Normal => break,
            }
        }
        unmatched_after != 0 && frequent * 4 < frequent + unmatched_before + unmatched_after
    };
    (0..kinds.len())
        .filter(|&i| match kinds[i] {
            Kind::Unmatched => false,
            Kind::Normal => true,
            Kind::Frequent => !surrounded_by_unmatched(i),
        })
        .map(|i| range.start + i)
        .collect()
}

const UNREACHED_FORWARD: isize = isize::MIN / 4;
const UNREACHED_BACKWARD: isize = isize::MAX / 4;

/// Furthest-reaching paths on each diagonal `k = x - y` of the current box.
struct Search<'a> {
    a: &'a [u32],
    b: &'a [u32],
    flags: Flags,
    forward: Vec<isize>,
    backward: Vec<isize>,
    max_cost: isize,
}

impl<'a> Search<'a> {
    fn new(a: &'a [u32], b: &'a [u32], minimal: bool) -> Self {
        Self {
            a,
            b,
            flags: Flags {
                old: vec![false; a.len()],
                new: vec![false; b.len()],
            },
            forward: Vec::new(),
            backward: Vec::new(),
            max_cost: if minimal { isize::MAX } else { MAX_COST },
        }
    }

    fn run(mut self) -> Flags {
        let (a, b) = (self.a, self.b);
        let mut boxes = vec![(0, a.len(), 0, b.len())];
        while let Some((mut a0, mut a1, mut b0, mut b1)) = boxes.pop() {
            while a0 < a1 && b0 < b1 && a[a0] == b[b0] {
                a0 += 1;
                b0 += 1;
            }
            while a0 < a1 && b0 < b1 && a[a1 - 1] == b[b1 - 1] {
                a1 -= 1;
                b1 -= 1;
            }
            if a0 == a1 {
                self.flags.new[b0..b1].fill(true);
            } else if b0 == b1 {
                self.flags.old[a0..a1].fill(true);
            } else {
                let (x, y) = self.split(a0 as isize, a1 as isize, b0 as isize, b1 as isize);
                boxes.push((x, a1, y, b1));
                boxes.push((a0, x, b0, y));
            }
        }
        self.flags
    }

    /// Return a point on an optimal path through the box or, past the cost
    /// limit, the end of the path that got furthest.
    fn split(&mut self, a0: isize, a1: isize, b0: isize, b1: isize) -> (usize, usize) {
        let (a, b) = (self.a, self.b);
        let (dmin, dmax) = (a0 - b1, a1 - b0);
        let (fmid, bmid) = (a0 - b0, a1 - b1);
        let odd = (fmid - bmid) & 1 != 0;
        let at = |k: isize| (k - dmin + 1) as usize;
        let size = (dmax - dmin + 3) as usize;
        self.forward.clear();
        self.forward.resize(size, UNREACHED_FORWARD);
        self.backward.clear();
        self.backward.resize(size, UNREACHED_BACKWARD);
        let mut x = a0;
        while x < a1 && x - fmid < b1 && a[x as usize] == b[(x - fmid) as usize] {
            x += 1;
        }
        self.forward[at(fmid)] = x;
        let mut x = a1;
        while x > a0 && x - bmid > b0 && a[x as usize - 1] == b[(x - bmid) as usize - 1] {
            x -= 1;
        }
        self.backward[at(bmid)] = x;
        let (mut flo, mut fhi, mut blo, mut bhi) = (fmid, fmid, bmid, bmid);
        let mut d = 0;
        loop {
            d += 1;
            let (lo, hi) = diagonals(fmid, d, dmin, dmax);
            let mut k = hi;
            while k >= lo {
                let from_left = (flo..=fhi)
                    .contains(&(k - 1))
                    .then(|| self.forward[at(k - 1)])
                    .filter(|&x| x != UNREACHED_FORWARD && x < a1)
                    .map(|x| x + 1);
                let from_above = (flo..=fhi)
                    .contains(&(k + 1))
                    .then(|| self.forward[at(k + 1)])
                    .filter(|&x| x != UNREACHED_FORWARD && x - k <= b1);
                let reached = from_left
                    .max(from_above)
                    .map_or(UNREACHED_FORWARD, |mut x| {
                        while x < a1 && x - k < b1 && a[x as usize] == b[(x - k) as usize] {
                            x += 1;
                        }
                        x
                    });
                self.forward[at(k)] = reached;
                if odd && reached != UNREACHED_FORWARD && (blo..=bhi).contains(&k) {
                    let back = self.backward[at(k)];
                    if back != UNREACHED_BACKWARD && back <= reached {
                        return (reached as usize, (reached - k) as usize);
                    }
                }
                k -= 2;
            }
            (flo, fhi) = (lo, hi);
            let (lo, hi) = diagonals(bmid, d, dmin, dmax);
            let mut k = hi;
            while k >= lo {
                let from_right = (blo..=bhi)
                    .contains(&(k + 1))
                    .then(|| self.backward[at(k + 1)])
                    .filter(|&x| x != UNREACHED_BACKWARD && x > a0)
                    .map(|x| x - 1);
                let from_below = (blo..=bhi)
                    .contains(&(k - 1))
                    .then(|| self.backward[at(k - 1)])
                    .filter(|&x| x != UNREACHED_BACKWARD && x - k >= b0);
                let start = match (from_right, from_below) {
                    (Some(right), Some(below)) => Some(right.min(below)),
                    (right, below) => right.or(below),
                };
                let reached = start.map_or(UNREACHED_BACKWARD, |mut x| {
                    while x > a0 && x - k > b0 && a[x as usize - 1] == b[(x - k) as usize - 1] {
                        x -= 1;
                    }
                    x
                });
                self.backward[at(k)] = reached;
                if !odd && reached != UNREACHED_BACKWARD && (flo..=fhi).contains(&k) {
                    let front = self.forward[at(k)];
                    if front != UNREACHED_FORWARD && reached <= front {
                        return (reached as usize, (reached - k) as usize);
                    }
                }
                k -= 2;
            }
            (blo, bhi) = (lo, hi);
            if d >= self.max_cost {
                return self.furthest((a0 + b0, a1 + b1), (flo, fhi), (blo, bhi), at);
            }
        }
    }

    /// The endpoint of whichever direction's search made more progress from
    /// its corner of the box (`corners` holds `x + y` of both corners).
    fn furthest(
        &self,
        corners: (isize, isize),
        (flo, fhi): (isize, isize),
        (blo, bhi): (isize, isize),
        at: impl Fn(isize) -> usize,
    ) -> (usize, usize) {
        let mut forward = (isize::MIN, 0);
        let mut k = fhi;
        while k >= flo {
            let x = self.forward[at(k)];
            if x != UNREACHED_FORWARD && 2 * x - k > forward.0 {
                forward = (2 * x - k, x);
            }
            k -= 2;
        }
        let mut backward = (isize::MAX, 0);
        let mut k = bhi;
        while k >= blo {
            let x = self.backward[at(k)];
            if x != UNREACHED_BACKWARD && 2 * x - k < backward.0 {
                backward = (2 * x - k, x);
            }
            k -= 2;
        }
        let (sum, x) = if forward.0 - corners.0 > corners.1 - backward.0 {
            forward
        } else {
            backward
        };
        (x as usize, (sum - x) as usize)
    }
}

/// Diagonals of parity `mid + d` that a `d`-step path from `mid` can reach
/// inside the box.
fn diagonals(mid: isize, d: isize, dmin: isize, dmax: isize) -> (isize, isize) {
    let mut lo = mid - d;
    if lo < dmin {
        lo += (dmin - lo + 1) / 2 * 2;
    }
    let mut hi = mid + d;
    if hi > dmax {
        hi -= (hi - dmax + 1) / 2 * 2;
    }
    (lo, hi)
}

/// Slide each change group in `x` (marks `cx`) across equal lines, merging
/// groups that become adjacent. A group that can line up with a change in the
/// other file (marks `cy`) ends there. Otherwise it ends at its lowest
/// position or, given the lines' `text`, where the indent heuristic puts it.
pub(super) fn compact(x: &[u32], cx: &mut [bool], cy: &[bool], text: Option<&[&[u8]]>) {
    let (nx, ny) = (x.len(), cy.len());
    let (mut i, mut j) = (0, 0);
    while i < nx {
        if !cx[i] {
            while j < ny && cy[j] {
                j += 1;
            }
            i += 1;
            j += 1;
            continue;
        }
        let mut group = Group {
            start: i,
            end: i,
            other_start: j,
            other_end: j,
        };
        while group.end < nx && cx[group.end] {
            group.end += 1;
        }
        while group.other_end < ny && cy[group.other_end] {
            group.other_end += 1;
        }
        let (earliest_end, aligned) = loop {
            let size = group.end - group.start;
            while group.start > 0 && x[group.start - 1] == x[group.end - 1] {
                group.slide_up(cx, cy);
                while group.start > 0 && cx[group.start - 1] {
                    group.start -= 1;
                }
            }
            let earliest_end = group.end;
            let mut aligned = group.aligned().then_some(group.end);
            while group.end < nx && x[group.start] == x[group.end] {
                group.slide_down(cx, cy);
                while group.end < nx && cx[group.end] {
                    group.end += 1;
                }
                if group.aligned() {
                    aligned = Some(group.end);
                }
            }
            if group.end - group.start == size {
                break (earliest_end, aligned);
            }
        };
        let target = aligned.or_else(|| {
            let text = text?;
            (group.end > earliest_end)
                .then(|| best_slider_end(text, earliest_end, group.end, group.end - group.start))
        });
        if let Some(target) = target {
            while group.end > target {
                group.slide_up(cx, cy);
            }
        }
        i = group.end;
        j = group.other_end;
    }
}

/// A run of changed lines and the run of changed lines (possibly empty) at the
/// matching place in the other file.
struct Group {
    start: usize,
    end: usize,
    other_start: usize,
    other_end: usize,
}

impl Group {
    fn aligned(&self) -> bool {
        self.other_start < self.other_end
    }

    fn slide_up(&mut self, cx: &mut [bool], cy: &[bool]) {
        cx[self.start - 1] = true;
        cx[self.end - 1] = false;
        self.start -= 1;
        self.end -= 1;
        self.other_end = self.other_start - 1;
        self.other_start = self.other_end;
        while self.other_start > 0 && cy[self.other_start - 1] {
            self.other_start -= 1;
        }
    }

    fn slide_down(&mut self, cx: &mut [bool], cy: &[bool]) {
        cx[self.start] = false;
        cx[self.end] = true;
        self.start += 1;
        self.end += 1;
        self.other_start = self.other_end + 1;
        self.other_end = self.other_start;
        while self.other_end < cy.len() && cy[self.other_end] {
            self.other_end += 1;
        }
    }
}

// Indent heuristic. Each position of a slidable group creates two splits, one
// above and one below it. A split is scored from the blank lines around it and
// the indentation of the nearest lines. The weights were fitted against the
// reference implementation's choices on real and generated histories.
const START_OF_FILE: i64 = 2;
const END_OF_FILE: i64 = -2;
const TOTAL_BLANK: i64 = -40;
const POST_BLANK: i64 = 7;
const INDENT: i64 = -4;
const INDENT_WITH_BLANK: i64 = 13;
const OUTDENT: i64 = 34;
const OUTDENT_WITH_BLANK: i64 = 23;
const DEDENT: i64 = 32;
const DEDENT_WITH_BLANK: i64 = 23;
const INDENT_WEIGHT: i64 = 84;
const MAX_SLIDE: usize = 100;

#[derive(Clone, Copy)]
struct SplitScore {
    indent: i64,
    penalty: i64,
}

/// Width of a line's leading whitespace with tab stops every 8 columns, or
/// `None` for a blank line.
fn line_indent(line: &[u8]) -> Option<i64> {
    let mut column = 0;
    for &byte in line {
        match byte {
            b' ' | b'\n' | b'\r' | 0x0c => column += 1,
            b'\t' => column += 8 - column % 8,
            _ => return Some(column),
        }
    }
    None
}

fn split_score(text: &[&[u8]], split: usize) -> SplitScore {
    let mut pre_blank = 0;
    let mut pre_indent = None;
    for line in text[..split.min(text.len())].iter().rev() {
        match line_indent(line) {
            Some(indent) => {
                pre_indent = Some(indent);
                break;
            }
            None => pre_blank += 1,
        }
    }
    let end_of_file = split >= text.len();
    let (line, post_blank, post_indent) = if end_of_file {
        (None, 0, None)
    } else {
        let mut post_blank = 0;
        let mut post_indent = None;
        for line in &text[split + 1..] {
            match line_indent(line) {
                Some(indent) => {
                    post_indent = Some(indent);
                    break;
                }
                None => post_blank += 1,
            }
        }
        (line_indent(text[split]), post_blank, post_indent)
    };
    let mut penalty = 0;
    if pre_indent.is_none() && pre_blank == 0 {
        penalty += START_OF_FILE;
    }
    if end_of_file {
        penalty += END_OF_FILE;
    }
    let blanks_after = if !end_of_file && line.is_none() {
        post_blank + 1
    } else {
        0
    };
    let blanks = pre_blank + blanks_after;
    penalty += TOTAL_BLANK * blanks + POST_BLANK * blanks_after;
    let effective = line.or(post_indent);
    let with_blank = blanks != 0;
    if let (Some(effective), Some(pre)) = (effective, pre_indent) {
        if effective > pre {
            penalty += if with_blank {
                INDENT_WITH_BLANK
            } else {
                INDENT
            };
        } else if effective < pre {
            let outdent = post_indent.is_some_and(|post| post > effective);
            penalty += match (outdent, with_blank) {
                (true, true) => OUTDENT_WITH_BLANK,
                (true, false) => OUTDENT,
                (false, true) => DEDENT_WITH_BLANK,
                (false, false) => DEDENT,
            };
        }
    }
    SplitScore {
        indent: effective.unwrap_or(-1),
        penalty,
    }
}

/// Where a slidable group of `size` lines should end, between `earliest` and
/// `latest`. Only the lowest positions are considered. They are scanned from
/// the top, and a later one replaces the best so far unless it is worse.
fn best_slider_end(text: &[&[u8]], earliest: usize, latest: usize, size: usize) -> usize {
    let first = earliest
        .max(latest.saturating_sub(size + 1))
        .max(latest.saturating_sub(MAX_SLIDE));
    let mut best: Option<(usize, SplitScore)> = None;
    for end in first..=latest {
        let (top, bottom) = (split_score(text, end - size), split_score(text, end));
        let score = SplitScore {
            indent: top.indent + bottom.indent,
            penalty: top.penalty + bottom.penalty,
        };
        let not_worse = best.is_none_or(|(_, held)| {
            INDENT_WEIGHT * (score.indent - held.indent).signum() + score.penalty - held.penalty
                <= 0
        });
        if not_worse {
            best = Some((end, score));
        }
    }
    best.map_or(latest, |(end, _)| end)
}
