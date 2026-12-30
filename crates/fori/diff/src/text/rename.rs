//! Rename detection (-M). Object equality and approximate similarity are
//! separate: even a perfect span score is not necessarily an exact rename.
use std::cmp::Reverse;
use std::collections::HashMap;

pub const MAX_SCORE: u16 = 60_000;

/// Sorted multiset of span fingerprints, weighted by bytes, not occurrences.
#[derive(Debug)]
pub struct Signature {
    size: usize,
    spans: Vec<(u32, u32)>,
}

impl Signature {
    /// Span boundaries and hash constants from Git diffcore-delta.c.
    pub fn new(data: &[u8], binary: bool) -> Self {
        let mut counts = HashMap::<u32, u32>::new();
        let mut input = data.iter().copied().take(data.len() as u32 as usize).peekable();
        while input.peek().is_some() {
            let (mut low, mut high) = (0u32, 0u32);
            let mut len = 0;
            while let Some(byte) = input.next() {
                if !binary && byte == b'\r' && input.peek() == Some(&b'\n') {
                    continue;
                }
                (low, high) = (((low << 7) | (high >> 25)).wrapping_add(byte.into()), (high << 7) | (low >> 25));
                len += 1;
                if len == 64 || byte == b'\n' {
                    break;
                }
            }
            let key = low.wrapping_add(high.wrapping_mul(97)) % 107_927;
            *counts.entry(key).or_default() += len;
        }
        let mut spans: Vec<_> = counts.into_iter().collect();
        spans.sort_unstable();
        Self { size: data.len(), spans }
    }

    /// Counts also used for break detection. Unmatched CR bytes are not literals.
    pub fn copied_and_added(&self, destination: &Self) -> (usize, usize) {
        let mut source = self.spans.iter().peekable();
        let (mut copied, mut added) = (0, 0);
        for &(key, n) in &destination.spans {
            while source.next_if(|s| s.0 < key).is_some() {}
            let common = source.next_if(|s| s.0 == key).map_or(0, |s| s.1.min(n));
            copied += common as usize;
            added += (n - common) as usize;
        }
        (copied, added)
    }

    pub fn score(&self, destination: &Self) -> u16 {
        self.score_at(destination, 0)
    }

    /// Like diffcore-rename, reject impossible sizes before walking either span list.
    pub fn score_at(&self, destination: &Self, minimum: u16) -> u16 {
        let size = self.size.max(destination.size);
        if !possible(self.size as u64, destination.size as u64, minimum) {
            return 0;
        }
        let (common, _) = self.copied_and_added(destination);
        ((common as u128 * u128::from(MAX_SCORE)) / size as u128) as u16
    }
}

/// Even copying every byte of the smaller file must reach the requested similarity.
pub fn possible(a: u64, b: u64, minimum: u16) -> bool {
    a.max(b) != 0 && u128::from(a.min(b)) * u128::from(MAX_SCORE) >= u128::from(a.max(b)) * u128::from(minimum)
}

/// A deleted or added path; omit empty blobs when --no-rename-empty is set.
#[derive(Clone, Copy)]
pub struct File<'a, Id> {
    pub path: &'a [u8],
    pub id: Id,
    pub mode: u32,
}
impl<Id> File<'_, Id> {
    fn base(&self) -> &[u8] {
        self.path.rsplit(|&c| c == b'/').next().unwrap_or_default()
    }
    fn regular(&self) -> bool {
        self.mode & 0o170000 == 0o100000
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Pair {
    pub source: usize,
    pub destination: usize,
    pub score: u16,
}

#[derive(Default, Debug)]
pub struct Matches {
    /// Pairs in destination order.
    pub pairs: Vec<Pair>,
    /// Nonzero if exhaustive search was skipped.
    pub needed_limit: usize,
    /// A nonempty inexact search supersedes earlier advice even when it fits.
    pub checked_limit: bool,
}

struct Pool<'a, 'p, Id> {
    files: &'a [File<'p, Id>],
    used: Vec<bool>,
}
impl<'a, 'p, Id> Pool<'a, 'p, Id> {
    fn new(files: &'a [File<'p, Id>]) -> Self {
        Self { files, used: vec![false; files.len()] }
    }
    fn remaining(&self) -> impl Iterator<Item = (usize, &'a File<'p, Id>)> + '_ {
        self.files.iter().enumerate().zip(&self.used).filter_map(|(item, used)| (!used).then_some(item))
    }
    fn names(&self) -> HashMap<&'a [u8], Option<usize>> {
        let mut names = HashMap::new();
        for (index, file) in self.remaining() {
            names.entry(file.base()).and_modify(|entry| *entry = None).or_insert(Some(index));
        }
        names
    }
    fn take(&mut self, i: usize) {
        if let Some(slot) = self.used.get_mut(i) {
            *slot = true;
        }
    }
}

fn exact<Id: Ord>(src: &mut Pool<'_, '_, Id>, dst: &mut Pool<'_, '_, Id>, copies: bool) -> Matches {
    let mut result = Matches::default();
    let mut exact: Vec<_> = src.files.iter().enumerate().collect();
    exact.sort_unstable_by_key(|(i, file)| (&file.id, *i));
    for (j, to) in dst.files.iter().enumerate() {
        let start = exact.partition_point(|(_, file)| file.id < to.id);
        let candidates = exact
            .iter()
            .skip(start)
            .take_while(|(_, file)| file.id == to.id)
            .filter(|(i, file)| {
                (copies || src.used.get(*i) == Some(&false)) && (file.mode == to.mode || file.regular() && to.regular())
            })
            .take(100);
        // An unused deletion and an equal basename each earn one point.
        if let Some(&(i, _)) = candidates
            .min_by_key(|(i, file)| u8::from(src.used.get(*i) == Some(&true)) + u8::from(file.base() != to.base()))
        {
            src.take(i);
            dst.take(j);
            result.pairs.push(Pair { source: i, destination: j, score: MAX_SCORE });
        }
    }
    result
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum CopySource {
    Deleted,
    Modified,
    Unchanged,
}

/// Copy detection keeps exact sources available, skips the basename shortcut,
/// and tries unused deletions before reusing any source from the same ranking.
/// The flag reports degradation from -C -C to -C, not a complete skip.
pub fn select_copies<Id: Ord>(
    sources: &[File<'_, Id>],
    destinations: &[File<'_, Id>],
    minimum: u16,
    limit: usize,
    kind: impl Fn(usize) -> CopySource,
    score: impl FnMut(usize, usize) -> u16,
) -> (Matches, bool) {
    let minimum = if minimum == 0 { MAX_SCORE / 2 } else { minimum.min(MAX_SCORE) };
    let mut src = Pool::new(sources);
    let mut dst = Pool::new(destinations);
    for (i, used) in src.used.iter_mut().enumerate() {
        *used = kind(i) != CopySource::Deleted;
    }
    let mut result = exact(&mut src, &mut dst, true);
    if minimum == MAX_SCORE || result.pairs.len() == destinations.len() {
        return (result, false);
    }
    let m = destinations.len() - result.pairs.len();
    result.checked_limit = !sources.is_empty();
    let mut eligible: Vec<_> = (0..sources.len()).collect();
    if over_limit(eligible.len(), m, limit) {
        result.needed_limit = sources.len().max(m);
        eligible.retain(|&i| kind(i) != CopySource::Unchanged);
        if over_limit(eligible.len(), m, limit) {
            return (result, false);
        }
    }
    let degraded = result.needed_limit != 0;
    exhaustive(&mut src, &mut dst, minimum, &eligible, true, score, &mut result);
    result.pairs.sort_unstable_by_key(|pair| pair.destination);
    (result, degraded)
}

fn over_limit(n: usize, m: usize, limit: usize) -> bool {
    limit != 0 && n as u128 * m as u128 > (limit as u128).pow(2)
}

/// Pass files in diff queue order. `score` receives indices into the original
/// lists and is called only for regular files. Limit zero means unlimited.
/// Selection phases and tie rules follow Git diffcore-rename.c.
pub fn select<Id: Ord>(
    sources: &[File<'_, Id>],
    destinations: &[File<'_, Id>],
    minimum: u16,
    limit: usize,
    mut score: impl FnMut(usize, usize) -> u16,
) -> Matches {
    let minimum = if minimum == 0 { MAX_SCORE / 2 } else { minimum.min(MAX_SCORE) };
    let mut src = Pool::new(sources);
    let mut dst = Pool::new(destinations);
    let mut result = exact(&mut src, &mut dst, false);
    if minimum == MAX_SCORE {
        return result;
    }
    let old = src.names();
    let new = dst.names();
    let threshold = minimum + (MAX_SCORE - minimum) / 2;
    for (i, file) in sources.iter().enumerate() {
        if !file.regular() || old.get(file.base()) != Some(&Some(i)) {
            continue;
        }
        if let Some(&Some(j)) = new.get(file.base())
            && destinations.get(j).is_some_and(File::regular)
        {
            let value = score(i, j);
            if value >= threshold {
                src.take(i);
                dst.take(j);
                result.pairs.push(Pair { source: i, destination: j, score: value });
            }
        }
    }
    let n = src.remaining().count();
    let m = dst.remaining().count();
    result.checked_limit = n != 0 && m != 0;
    if over_limit(n, m, limit) {
        result.needed_limit = n.max(m);
    } else if n != 0 && m != 0 {
        let eligible: Vec<_> = src.remaining().map(|(i, _)| i).collect();
        exhaustive(&mut src, &mut dst, minimum, &eligible, false, score, &mut result);
    }
    result.pairs.sort_unstable_by_key(|pair| pair.destination);
    result
}

type Candidate = ((u16, bool), usize);

fn exhaustive<Id>(
    src: &mut Pool<'_, '_, Id>,
    dst: &mut Pool<'_, '_, Id>,
    minimum: u16,
    eligible: &[usize],
    copies: bool,
    mut score: impl FnMut(usize, usize) -> u16,
    result: &mut Matches,
) {
    if !eligible.is_empty() {
        let mut candidates = Vec::new();
        for (j, to) in dst.remaining() {
            if !to.regular() {
                continue;
            }
            // Keep slot order: replacing the first worst candidate can
            // change which of two later ties wins the stable global sort.
            let mut slots: [Option<Candidate>; 4] = [None; 4];
            for &i in eligible {
                let Some(from) = src.files.get(i) else { continue };
                let value = if from.regular() { score(i, j) } else { 0 };
                let rank = (value, from.base() == to.base());
                if let Some(slot) = slots.iter_mut().min_by_key(|entry| entry.map(|e| e.0))
                    && slot.is_none_or(|e| rank > e.0)
                {
                    *slot = Some((rank, i));
                }
            }
            for ((value, same), i) in slots.into_iter().flatten() {
                if value >= minimum {
                    candidates.push((Reverse((value, same)), Pair { source: i, destination: j, score: value }));
                }
            }
        }
        candidates.sort_by_key(|entry| entry.0);
        for reuse in [false, true] {
            if reuse && !copies {
                break;
            }
            for &(_, pair) in &candidates {
                if (reuse || src.used.get(pair.source) == Some(&false))
                    && dst.used.get(pair.destination) == Some(&false)
                {
                    src.take(pair.source);
                    dst.take(pair.destination);
                    result.pairs.push(pair);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn file(path: &[u8], id: u32) -> File<'_, u32> {
        File { path, id, mode: 0o100644 }
    }

    #[test]
    fn exact_then_basename_before_limit() {
        let src = [file(b"a/k", 1), file(b"a/m", 2), file(b"a/x", 1), file(b"a/y", 3)];
        let dst = [file(b"b/g", 4), file(b"b/m", 5), file(b"b/x", 1), file(b"b/z", 6)];
        let result = select(&src, &dst, 0, 1, |i, j| {
            assert_eq!((i, j), (1, 1));
            45000
        });
        assert_eq!(result.needed_limit, 2);
        assert_eq!(
            result.pairs,
            [Pair { source: 1, destination: 1, score: 45000 }, Pair { source: 2, destination: 2, score: MAX_SCORE }]
        );
    }
    #[test]
    fn copies_keep_exact_sources_but_limit_scoring_to_changes() {
        let src = [file(b"a", 1), file(b"b", 2), file(b"c", 3)];
        let dst = [file(b"x", 1), file(b"y", 1), file(b"z", 4)];
        let kind = |i| if i == 1 { CopySource::Modified } else { CopySource::Unchanged };
        let (found, degraded) = select_copies(&src, &dst, 0, 1, kind, |i, j| {
            assert_eq!((i, j), (1, 2));
            45000
        });
        assert!(degraded);
        assert_eq!(found.needed_limit, 3);
        assert_eq!(found.pairs.iter().map(|p| p.source).collect::<Vec<_>>(), [0, 0, 1]);
        let (skipped, degraded) = select_copies(&src, &dst, 0, 1, |_| CopySource::Modified, |_, _| unreachable!());
        assert!(!degraded);
        assert_eq!(skipped.needed_limit, 3);
        assert_eq!(skipped.pairs, found.pairs[..2]);
    }

    #[test]
    fn copy_pass_reuses_the_same_four_slots() {
        let src = [file(b"a", 1), file(b"b", 2), file(b"c", 3), file(b"d", 4), file(b"e", 5)];
        let dst = [file(b"x", 6), file(b"y", 7)];
        let kind = |i| if i == 4 { CopySource::Deleted } else { CopySource::Modified };
        let mut calls = 0;
        let (found, _) = select_copies(&src, &dst, 0, 0, kind, |i, _| {
            calls += 1;
            if i == 0 { 31000 } else { 35000 }
        });
        assert_eq!(calls, 10);
        assert_eq!(found.pairs.iter().map(|p| p.source).collect::<Vec<_>>(), [4, 4]);
    }

    #[test]
    fn only_remaining_candidates_reset_advice() {
        let src = [file(b"old/a", 1)];
        let same = [file(b"new/a", 2)];
        let other = [file(b"new/b", 3)];
        let exact = [file(b"new/c", 1)];
        for (dst, checked) in [(&same, false), (&other, true), (&exact, false)] {
            let found = select(&src, dst, 0, 1, |_, _| 49000);
            assert_eq!(found.checked_limit, checked);
            assert_eq!(found.needed_limit, 0);
            let (copies, _) = select_copies(&src, dst, 0, 1, |_| CopySource::Deleted, |_, _| 49000);
            assert_eq!(copies.checked_limit, dst[0].id != 1);
        }
        assert!(!select(&src, &other, MAX_SCORE, 1, |_, _| unreachable!()).checked_limit);
    }

    #[test]
    fn stable_four_slot_ties() {
        let src = [file(b"a", 1), file(b"b", 2), file(b"c", 3), file(b"d", 4), file(b"e", 5)];
        let dst = [file(b"f", 6), file(b"g", 7), file(b"h", 8), file(b"i", 9), file(b"j", 10)];
        let result = select(&src, &dst, 0, 0, |i, _| if i == 0 { 31000 } else { 35000 });
        // The fifth score replaces slot zero, so it wins the tie.
        assert_eq!(result.pairs.iter().map(|p| p.source).collect::<Vec<_>>(), [4, 1, 2, 3]);
    }
    #[test]
    fn size_bound_includes_the_threshold() {
        assert!(!possible(4096, (1 << 36) + 1, MAX_SCORE / 2));
        assert!(possible(u64::MAX, u64::MAX, MAX_SCORE));
        let a = Signature::new(b"a\n", false);
        let b = Signature::new(b"a\nb\n", false);
        assert_eq!(a.score_at(&b, 30000), 30000);
        assert_eq!(b.score_at(&a, 30001), 0);
        assert_eq!(a.score_at(&b, 30001), 0);
    }

    #[test]
    fn final_span_and_crlf() {
        let old = Signature::new(b"a\r\nb", false);
        let new = Signature::new(b"a\nb", false);
        assert_eq!(old.copied_and_added(&new), (3, 0));
        assert_eq!(old.score(&new), 45000);
        assert_eq!(Signature::new(b"a\r\nb", true).score(&new), 15000);
    }
}
