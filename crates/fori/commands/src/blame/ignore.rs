//! Ordered fuzzy correspondence for revisions omitted by the user.
use super::spans::Span;
use fori_core::{Error, HashKind, Id, Result};
use std::collections::HashSet;
use std::os::unix::ffi::OsStrExt;

pub(super) fn resolve<H: HashKind>(
    ctx: &crate::Context<'_>,
    store: &fori_odb::ObjectStore<H>,
    opts: &super::Options,
) -> Result<HashSet<Id<H>>> {
    let mut ids = HashSet::new();
    let config = ctx.repo.config.get("blame.ignorerevsfile").map(std::ffi::OsStr::from_bytes);
    for name in config.into_iter().chain(opts.ignore_files.iter().map(|p| p.as_os_str())) {
        if name.is_empty() {
            ids.clear();
            continue;
        }
        let path = ctx.cwd.join(name);
        let data = std::fs::read(&path).map_err(|e| Error::io("read ignored revisions", path, e))?;
        for line in data.split(|&b| b == b'\n') {
            let hex = line.split(|&b| b == b'#').next().unwrap_or_default().trim_ascii();
            if !hex.is_empty() {
                ids.insert(Id::parse(hex)?);
            }
        }
    }
    for rev in &opts.ignore {
        ids.insert(crate::ranges::commit(ctx, store, rev)?);
    }
    if !ids.is_empty()
        && (ctx.repo.config.boolean("blame.markignoredlines", false)?
            || ctx.repo.config.boolean("blame.markunblamablelines", false)?)
    {
        return Err(Error::unsupported("blame ignored-line markers"));
    }
    Ok(ids)
}
use fori_diff::text::Edit;
use std::ops::Range;

// Git blame.c:get_fingerprint counts adjacent, folded byte pairs including
// word boundaries. Sorted multisets allow both operations without a hash map.
struct Fingerprints {
    pairs: Vec<u16>,
    lines: Vec<Range<usize>>,
}

impl Fingerprints {
    fn new(data: &[u8]) -> Result<Self> {
        let mut pairs = Vec::new();
        let mut lines = Vec::new();
        for line in data.split_inclusive(|&b| b == b'\n') {
            let start = pairs.len();
            let mut prev = 0;
            for byte in line.iter().copied().chain([0]) {
                let next = if byte.is_ascii_whitespace() { 0 } else { byte.to_ascii_lowercase() };
                if prev != 0 || next != 0 {
                    pairs.push(u16::from_le_bytes([prev, next]));
                }
                prev = next;
            }
            pairs.get_mut(start..).ok_or_else(invalid)?.sort_unstable();
            lines.push(start..pairs.len());
        }
        Ok(Self { pairs, lines })
    }

    fn get(&self, i: usize) -> Result<&[u16]> {
        self.pairs.get(self.lines.get(i).ok_or_else(invalid)?.clone()).ok_or_else(invalid)
    }

    fn remove(&mut self, i: usize, mut other: &[u16]) -> Result<()> {
        let range = self.lines.get(i).ok_or_else(invalid)?.clone();
        for pair in self.pairs.get_mut(range).ok_or_else(invalid)? {
            while let Some((first, tail)) = other.split_first() {
                if *first > *pair {
                    break;
                }
                other = tail;
                if *first == *pair {
                    // A zero pair is never emitted. Mark the occurrence used
                    // without moving the following lines or allocating a set.
                    *pair = 0;
                    break;
                }
            }
        }
        Ok(())
    }
}

fn common(a: &[u16], b: &[u16]) -> usize {
    let mut rest = b;
    let mut count = 0usize;
    for item in a {
        while let Some((first, tail)) = rest.split_first() {
            if first > item {
                break;
            }
            rest = tail;
            if first == item {
                count = count.saturating_add(1);
                break;
            }
        }
    }
    count
}

#[test]
fn consume_repeated_pairs_once() -> Result<()> {
    let mut old = Fingerprints::new(b"AAAA\nnext line\n")?;
    let patch = Fingerprints::new(b"aa\nnext line\n")?;
    assert_eq!(common(old.get(0)?, patch.get(0)?), 3);
    old.remove(0, patch.get(0)?)?;
    assert_eq!(common(old.get(0)?, patch.get(0)?), 1);
    old.remove(0, patch.get(0)?)?;
    assert_eq!(common(old.get(0)?, patch.get(0)?), 1);
    assert_eq!(old.get(1)?, patch.get(1)?);
    Ok(())
}

fn invalid() -> Error {
    Error::corrupt("blame fingerprint outside file")
}

// Git blame.c:fuzzy_find_matching_lines. Pick the strongest correspondence,
// then constrain both halves to remain in order. A split line can contribute
// to both halves, but each of its pairs can only be consumed once.
fn align(old: &mut Fingerprints, new: &Fingerprints, edit: &Edit, mapping: &mut [Option<usize>]) -> Result<()> {
    if edit.old.is_empty() || edit.new.is_empty() {
        return Ok(());
    }
    let mut stack = vec![(edit.old.clone(), edit.new.clone())];
    while let Some((a, b)) = stack.pop() {
        let mut best = None;
        let mut certainty = 0;
        for j in b.clone() {
            let target = new.get(j)?;
            let scaled =
                j.saturating_sub(edit.new.start).saturating_mul(2).saturating_add(1).saturating_mul(edit.old.len());
            let center = edit.old.start.saturating_add(scaled / edit.new.len().saturating_mul(2));
            let mut first = 0usize;
            let mut second = 0usize;
            let mut choice = 0;
            for i in a.start.max(center.saturating_sub(10))..a.end.min(center.saturating_add(11)) {
                let score = common(old.get(i)?, target).saturating_mul(1000usize.saturating_sub(i.abs_diff(center)));
                if score > first {
                    second = first;
                    first = score;
                    choice = i;
                } else {
                    second = second.max(score);
                }
            }
            let weight = first.saturating_mul(2).saturating_sub(second);
            if weight > certainty {
                best = Some((choice, j));
                certainty = weight;
            }
        }
        let Some((i, j)) = best else { continue };
        *mapping.get_mut(j).ok_or_else(invalid)? = Some(i);
        old.remove(i, new.get(j)?)?;
        if j.saturating_add(1) < b.end {
            stack.push((i..a.end, j.saturating_add(1)..b.end));
        }
        if b.start < j {
            stack.push((a.start..i.saturating_add(1), b.start..j));
        }
    }
    Ok(())
}

fn fallback(old: &Fingerprints, target: &[u16], j: usize) -> Result<Option<usize>> {
    let mut best = None;
    for i in 0..old.lines.len() {
        let score = common(old.get(i)?, target);
        if score >= 10 {
            best = best.max(Some((score, std::cmp::Reverse(i.abs_diff(j)), i)));
        }
    }
    Ok(best.map(|(_, _, i)| i))
}

fn append(lines: &mut Vec<Span>, final_line: usize, source: usize) {
    if let Some(last) = lines.last_mut()
        && last.source.end == source
        && last.final_line.saturating_add(last.source.len()) == final_line
    {
        last.source.end = source.saturating_add(1);
    } else {
        lines.push(Span { final_line, source: Range { start: source, end: source.saturating_add(1) } });
    }
}

pub(super) fn pass(suspects: &mut Vec<Span>, parent: &[u8], current: &[u8], edits: &[Edit]) -> Result<Vec<Span>> {
    let mut old = Fingerprints::new(parent)?;
    let new = Fingerprints::new(current)?;
    let mut mapping = vec![None; new.lines.len()];
    for edit in edits {
        if suspects.iter().any(|s| s.source.start < edit.new.end && s.source.end > edit.new.start) {
            align(&mut old, &new, edit, &mut mapping)?;
            // Later edits consume other parent pairs. Resolve this hunk's
            // fallback while the rest of the parent is still available.
            for j in edit.new.clone() {
                let slot = mapping.get_mut(j).ok_or_else(invalid)?;
                if slot.is_none() {
                    *slot = fallback(&old, new.get(j)?, j)?;
                }
            }
        }
    }
    let mut passed = Vec::new();
    let mut remaining = Vec::new();
    for span in suspects.drain(..) {
        for (offset, j) in span.source.enumerate() {
            let dest = span.final_line.saturating_add(offset);
            if let Some(i) = mapping.get(j).copied().flatten() {
                append(&mut passed, dest, i);
            } else {
                append(&mut remaining, dest, j);
            }
        }
    }
    passed.sort_by_key(|s| s.source.start);
    *suspects = remaining;
    Ok(passed)
}
