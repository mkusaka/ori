//! Sliding and indent scoring rules from Git xdiff/xdiffi.c.
use super::{Side, lines::space};
use std::ops::Range;

fn indent(line: &[u8]) -> i32 {
    let mut col = 0;
    for &byte in line {
        match byte {
            b' ' => col += 1,
            b'\t' => col += 8 - col % 8,
            c if space(c) => (),
            _ => return col,
        }
        if col >= 200 {
            return 200;
        }
    }
    -1
}
fn nearest(lines: impl Iterator<Item = i32>) -> (i32, i32) {
    let mut blanks = 0;
    for n in lines {
        if n >= 0 {
            return (blanks, n);
        }
        blanks += 1;
        if blanks == 20 {
            return (20, 0);
        }
    }
    (blanks, -1)
}
fn split(side: &Side, bytes: &[u8], pos: usize) -> (i32, i32) {
    let depth = |i| indent(side.line(bytes, i));
    let (before, prev) = nearest((0..pos).rev().map(depth));
    let (after, next) = nearest((pos + 1..side.ids.len()).map(depth));
    let (post, level) = match depth(pos) {
        -1 => (after + 1, next),
        n => (0, n),
    };
    let blank = post + before != 0;
    let edge = i32::from(pos == 0) + 21 * i32::from(pos == side.ids.len());
    let relative = match () {
        _ if level < 0 || prev < 0 || level == prev => 0,
        _ if level > prev => {
            if blank {
                10
            } else {
                -4
            }
        }
        _ if blank => 17,
        _ if next > level => 24,
        _ => 23,
    };
    (level, edge + relative - 30 * before - 24 * post)
}
fn preferred(side: &Side, bytes: &[u8], g: &Range<usize>, first: usize) -> usize {
    let first = first.max(g.start.saturating_sub(1)).max(g.end.saturating_sub(100));
    let mut best = None;
    for end in first..=g.end {
        let (a, b) = split(side, bytes, end);
        let (c, d) = split(side, bytes, end - g.len());
        let (level, cost) = (a + c, b + d);
        if best.is_none_or(|(_, l, p): (usize, i32, i32)| 60 * (level - l).signum() + cost <= p) {
            best = Some((end, level, cost));
        }
    }
    best.map_or(g.end, |entry| entry.0)
}

pub(super) fn group(side: &Side, start: usize) -> Range<usize> {
    let mut end = start;
    while side.changed.get(end) == Some(&true) {
        end += 1;
    }
    start..end
}
fn previous(side: &Side, end: usize) -> Range<usize> {
    let mut start = end;
    while start > 0 && side.changed[start - 1] {
        start -= 1;
    }
    start..end
}
fn up(side: &mut Side, g: &mut Range<usize>, other: &Side, peer: &mut Range<usize>) -> bool {
    if g.start == 0 || side.ids[g.start - 1] != side.ids[g.end - 1] {
        return false;
    }
    side.changed.swap(g.start - 1, g.end - 1);
    g.end -= 1;
    g.start = previous(side, g.start - 1).start;
    *peer = previous(other, peer.start - 1);
    true
}
fn settle(side: &mut Side, g: &mut Range<usize>, other: &Side, peer: &mut Range<usize>, bytes: &[u8], heuristic: bool) {
    let (first, aligned) = loop {
        let size = g.len();
        while up(side, g, other, peer) {}
        let first = g.end;
        let mut aligned = (peer.start != peer.end).then_some(first);
        while g.end < side.ids.len() && side.ids[g.start] == side.ids[g.end] {
            side.changed.swap(g.start, g.end);
            g.start += 1;
            g.end = group(side, g.end + 1).end;
            *peer = group(other, peer.end + 1);
            if peer.start != peer.end {
                aligned = Some(g.end);
            }
        }
        if g.len() == size {
            break (first, aligned);
        }
    };
    let target =
        aligned.unwrap_or_else(|| if heuristic && first < g.end { preferred(side, bytes, g, first) } else { g.end });
    while g.end > target && up(side, g, other, peer) {}
}
pub(super) fn compact(
    side: &mut Side,
    other: &mut Side,
    bytes: &[u8],
    options: super::Options<'_>,
    search: &mut super::myers::Search,
) {
    let (mut g, mut peer) = (group(side, 0), group(other, 0));
    loop {
        if !g.is_empty() {
            let initial = g.clone();
            settle(side, &mut g, other, &mut peer, bytes, options.indent_heuristic);
            // Histogram can slide a previously rejected common block into
            // the replacement. Recover it before advancing both cursors.
            if matches!(options.algorithm, super::Algorithm::Histogram) && g != initial && !peer.is_empty() {
                side.changed[g.clone()].fill(false);
                other.changed[peer.clone()].fill(false);
                search.compare(side, other, g.clone(), peer.clone(), options.minimal);
            }
        }
        if g.end == side.ids.len() {
            break;
        }
        g = group(side, g.end + 1);
        peer = group(other, peer.end + 1);
    }
}
