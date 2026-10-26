//! Byte-oriented line diffing and unified patch generation.
//!
//! This module deliberately has no dependency on Git or process execution. It
//! operates on blob contents and reports the textual patch body plus change
//! counts; path and extended-header formatting belong to callers.

use std::collections::HashMap;

mod myers;

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum Algorithm {
    #[default]
    Myers,
    Minimal,
    Patience,
    Histogram,
    Anchored(Vec<Vec<u8>>),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Whitespace {
    #[default]
    Exact,
    IgnoreAll,
    IgnoreChange,
    IgnoreSpaceAtEol,
    IgnoreCrAtEol,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiffOptions {
    pub algorithm: Algorithm,
    pub whitespace: Whitespace,
    pub ignore_blank_lines: bool,
    /// POSIX-ERE-like byte patterns. Supported syntax is documented by
    /// `regex_matches` below (anchors, alternatives, groups, classes, and the
    /// usual single-byte quantifiers).
    pub ignore_matching_lines: Vec<Vec<u8>>,
    pub context: usize,
    pub inter_hunk_context: usize,
    pub function_context: bool,
    pub indent_heuristic: bool,
    /// Optional byte regular expression selected by a diff driver's xfuncname.
    pub function_pattern: Option<Vec<u8>>,
}

impl Default for DiffOptions {
    fn default() -> Self {
        Self {
            algorithm: Algorithm::Myers,
            whitespace: Whitespace::Exact,
            ignore_blank_lines: false,
            ignore_matching_lines: Vec::new(),
            context: 3,
            inter_hunk_context: 0,
            function_context: false,
            indent_heuristic: true,
            function_pattern: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DiffResult {
    Binary,
    Text {
        patch: Vec<u8>,
        insertions: usize,
        deletions: usize,
    },
}

#[derive(Debug, Clone, Copy)]
struct Line<'a> {
    bytes: &'a [u8],
    terminated: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Op {
    Equal(usize, usize),
    Delete(usize),
    Insert(usize),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EditRange {
    pub old_start: usize,
    pub old_end: usize,
    pub new_start: usize,
    pub new_end: usize,
}

/// Compare two blob contents and return the unified hunk body.
pub fn diff(old: &[u8], new: &[u8], options: &DiffOptions) -> DiffResult {
    let Some((old_lines, new_lines, ops)) = compute_ops(old, new, options) else {
        return DiffResult::Binary;
    };
    let (patch, insertions, deletions) = render(&ops, &old_lines, &new_lines, options);
    DiffResult::Text {
        patch,
        insertions,
        deletions,
    }
}

/// Return the matching old/new line indexes selected by the configured diff
/// algorithm. The pair indexes are zero-based and preserve diff tie-breaking.
pub fn matching_lines(
    old: &[u8],
    new: &[u8],
    options: &DiffOptions,
) -> Option<Vec<(usize, usize)>> {
    if old.is_empty() || new.is_empty() {
        return Some(Vec::new());
    }
    let (_, _, ops) = compute_ops(old, new, options)?;
    Some(
        ops.into_iter()
            .filter_map(|op| match op {
                Op::Equal(old, new) => Some((old, new)),
                Op::Delete(_) | Op::Insert(_) => None,
            })
            .collect(),
    )
}

/// Return the changed line ranges selected by the same diff machinery used by
/// `diff`. The merge engine consumes these ranges without parsing a rendered
/// patch, whose textual form cannot represent arbitrary input bytes safely.
pub fn edit_ranges(old: &[u8], new: &[u8], options: &DiffOptions) -> Option<Vec<EditRange>> {
    let (_, _, ops) = compute_ops(old, new, options)?;
    let mut ranges = Vec::new();
    let (mut old_cursor, mut new_cursor) = (0, 0);
    let mut at = 0;
    while at < ops.len() {
        if let Op::Equal(old, new) = ops[at] {
            old_cursor = old + 1;
            new_cursor = new + 1;
            at += 1;
            continue;
        }
        let (old_start, new_start) = (old_cursor, new_cursor);
        while at < ops.len() {
            match ops[at] {
                Op::Equal(..) => break,
                Op::Delete(index) => old_cursor = index + 1,
                Op::Insert(index) => new_cursor = index + 1,
            }
            at += 1;
        }
        ranges.push(EditRange {
            old_start,
            old_end: old_cursor,
            new_start,
            new_end: new_cursor,
        });
    }
    Some(ranges)
}

fn compute_ops<'a>(
    old: &'a [u8],
    new: &'a [u8],
    options: &DiffOptions,
) -> Option<(Vec<Line<'a>>, Vec<Line<'a>>, Vec<Op>)> {
    if old[..old.len().min(8_000)].contains(&0) || new[..new.len().min(8_000)].contains(&0) {
        return None;
    }
    let old_lines = lines(old);
    let new_lines = lines(new);
    let (old_kept, _) = if options.context == 0 {
        unchanged_tail_cut(old, new)
    } else {
        (old.len(), new.len())
    };
    let tail = lines(&old[old_kept..]).len();
    let old_head = &old_lines[..old_lines.len() - tail];
    let new_head = &new_lines[..new_lines.len() - tail];
    let (a, b) = line_classes(old_head, new_head, options.whitespace);
    let mode = options.whitespace;
    let mut flags = match &options.algorithm {
        Algorithm::Myers => myers::diff(&a, &b, false),
        Algorithm::Minimal => myers::diff(&a, &b, true),
        Algorithm::Patience => flags_from_ops(&patience(old_head, new_head, mode), &a, &b),
        Algorithm::Histogram => flags_from_ops(&histogram(old_head, new_head, mode), &a, &b),
        Algorithm::Anchored(prefixes) => {
            flags_from_ops(&anchored(old_head, new_head, mode, prefixes), &a, &b)
        }
    };
    let old_text: Vec<&[u8]> = old_head.iter().map(|line| line.bytes).collect();
    let new_text: Vec<&[u8]> = new_head.iter().map(|line| line.bytes).collect();
    let heuristic = options.indent_heuristic;
    myers::compact(
        &a,
        &mut flags.old,
        &flags.new,
        heuristic.then_some(&old_text),
    );
    myers::compact(
        &b,
        &mut flags.new,
        &flags.old,
        heuristic.then_some(&new_text),
    );
    let mut ops = ops_from_flags(&flags);
    let (old_len, new_len) = (old_head.len(), new_head.len());
    ops.extend((0..tail).map(|i| Op::Equal(old_len + i, new_len + i)));
    suppress_ignored_changes(&mut ops, &old_lines, &new_lines, options);
    normalize_change_order(&mut ops);
    Some((old_lines, new_lines, ops))
}

/// One equivalence class id per line, shared by both sides.
fn line_classes(old: &[Line<'_>], new: &[Line<'_>], mode: Whitespace) -> (Vec<u32>, Vec<u32>) {
    let mut classes = HashMap::new();
    let mut class = |line: &Line<'_>| {
        let next = classes.len() as u32;
        *classes.entry(comparison_key(line, mode)).or_insert(next)
    };
    let a = old.iter().map(&mut class).collect();
    let b = new.iter().map(&mut class).collect();
    (a, b)
}

fn flags_from_ops(ops: &[Op], a: &[u32], b: &[u32]) -> myers::Flags {
    let mut flags = myers::Flags {
        old: vec![false; a.len()],
        new: vec![false; b.len()],
    };
    for op in ops {
        match *op {
            Op::Delete(i) => flags.old[i] = true,
            Op::Insert(j) => flags.new[j] = true,
            Op::Equal(..) => {}
        }
    }
    flags
}

fn ops_from_flags(flags: &myers::Flags) -> Vec<Op> {
    let (old, new) = (&flags.old, &flags.new);
    let mut ops = Vec::with_capacity(old.len() + new.len());
    let (mut i, mut j) = (0, 0);
    while i < old.len() || j < new.len() {
        if i < old.len() && old[i] {
            ops.push(Op::Delete(i));
            i += 1;
        } else if j < new.len() && new[j] {
            ops.push(Op::Insert(j));
            j += 1;
        } else {
            ops.push(Op::Equal(i, j));
            i += 1;
            j += 1;
        }
    }
    ops
}

/// The default matcher without sliding, for the patience and histogram
/// algorithms' regions that have no anchor line.
fn myers(old: &[Line<'_>], new: &[Line<'_>], mode: Whitespace) -> Vec<Op> {
    let (a, b) = line_classes(old, new, mode);
    ops_from_flags(&myers::diff(&a, &b, false))
}

/// Byte lengths of `old` and `new` left for line matching when no context is
/// wanted: the shared tail is dropped in whole 1024-byte blocks, then the cut
/// moves forward to the end of the line it falls in.
fn unchanged_tail_cut(old: &[u8], new: &[u8]) -> (usize, usize) {
    const BLOCK: usize = 1024;
    let common = old
        .iter()
        .rev()
        .zip(new.iter().rev())
        .take_while(|(a, b)| a == b)
        .count();
    let trimmed = common / BLOCK * BLOCK;
    if trimmed == 0 {
        return (old.len(), new.len());
    }
    let cut = old.len() - trimmed;
    let keep = old[cut..]
        .iter()
        .position(|&byte| byte == b'\n')
        .map_or(old.len(), |at| cut + at + 1);
    (keep, new.len() - (old.len() - keep))
}

fn lines(data: &[u8]) -> Vec<Line<'_>> {
    if data.is_empty() {
        return Vec::new();
    }
    let mut out = Vec::new();
    let mut start = 0;
    for (i, &byte) in data.iter().enumerate() {
        if byte == b'\n' {
            out.push(Line {
                bytes: &data[start..i],
                terminated: true,
            });
            start = i + 1;
        }
    }
    if start < data.len() {
        out.push(Line {
            bytes: &data[start..],
            terminated: false,
        });
    }
    out
}

fn comparable(line: &Line<'_>, mode: Whitespace) -> Vec<u8> {
    let bytes = line.bytes;
    match mode {
        Whitespace::Exact => bytes.to_vec(),
        Whitespace::IgnoreAll => bytes.iter().copied().filter(|b| !is_space(*b)).collect(),
        Whitespace::IgnoreChange => {
            let mut out = Vec::with_capacity(bytes.len());
            let mut in_space = false;
            for &byte in bytes {
                if is_space(byte) {
                    if !in_space {
                        out.push(b' ');
                        in_space = true;
                    }
                } else {
                    out.push(byte);
                    in_space = false;
                }
            }
            while out.last() == Some(&b' ') {
                out.pop();
            }
            out
        }
        Whitespace::IgnoreSpaceAtEol => {
            let end = bytes
                .iter()
                .rposition(|b| !is_space(*b))
                .map_or(0, |i| i + 1);
            bytes[..end].to_vec()
        }
        Whitespace::IgnoreCrAtEol => bytes.strip_suffix(b"\r").unwrap_or(bytes).to_vec(),
    }
}

fn is_space(byte: u8) -> bool {
    matches!(byte, b' ' | b'\t' | b'\n' | b'\r' | 0x0b | 0x0c)
}

fn comparison_key(line: &Line<'_>, mode: Whitespace) -> (Vec<u8>, bool) {
    (
        comparable(line, mode),
        mode == Whitespace::Exact && line.terminated,
    )
}

fn same(a: &Line<'_>, b: &Line<'_>, mode: Whitespace) -> bool {
    if mode == Whitespace::Exact {
        return a.bytes == b.bytes && a.terminated == b.terminated;
    }
    comparison_key(a, mode) == comparison_key(b, mode)
}

fn patience(old: &[Line<'_>], new: &[Line<'_>], mode: Whitespace) -> Vec<Op> {
    patience_range(old, new, mode, 0, old.len(), 0, new.len())
}

fn patience_range(
    old: &[Line<'_>],
    new: &[Line<'_>],
    mode: Whitespace,
    old_start: usize,
    old_end: usize,
    new_start: usize,
    new_end: usize,
) -> Vec<Op> {
    if old_start == old_end {
        return (new_start..new_end).map(Op::Insert).collect();
    }
    if new_start == new_end {
        return (old_start..old_end).map(Op::Delete).collect();
    }
    let mut old_counts: HashMap<(Vec<u8>, bool), (usize, usize)> = HashMap::new();
    let mut new_counts: HashMap<(Vec<u8>, bool), (usize, usize)> = HashMap::new();
    for (i, line) in old.iter().enumerate().take(old_end).skip(old_start) {
        let key = comparison_key(line, mode);
        let entry = old_counts.entry(key).or_insert((0, i));
        entry.0 += 1;
    }
    for (i, line) in new.iter().enumerate().take(new_end).skip(new_start) {
        let key = comparison_key(line, mode);
        let entry = new_counts.entry(key).or_insert((0, i));
        entry.0 += 1;
    }
    let mut candidates = Vec::new();
    for (key, &(count, i)) in &old_counts {
        if count == 1
            && let Some(&(new_count, j)) = new_counts.get(key)
            && new_count == 1
        {
            candidates.push((i, j));
        }
    }
    candidates.sort_unstable_by_key(|&(i, _)| i);
    let anchors = longest_increasing_anchors(&candidates);
    if anchors.is_empty() {
        return myers(&old[old_start..old_end], &new[new_start..new_end], mode)
            .into_iter()
            .map(|op| shift_op(op, old_start, new_start))
            .collect();
    }
    let mut out = Vec::new();
    let (mut oi, mut nj) = (old_start, new_start);
    for (i, j) in anchors {
        out.extend(patience_range(old, new, mode, oi, i, nj, j));
        out.push(Op::Equal(i, j));
        oi = i + 1;
        nj = j + 1;
    }
    out.extend(patience_range(old, new, mode, oi, old_end, nj, new_end));
    out
}

fn longest_increasing_anchors(pairs: &[(usize, usize)]) -> Vec<(usize, usize)> {
    if pairs.is_empty() {
        return Vec::new();
    }
    let mut tails: Vec<usize> = Vec::new();
    let mut prev = vec![None; pairs.len()];
    for (i, &(_, value)) in pairs.iter().enumerate() {
        let slot = tails.partition_point(|&idx| pairs[idx].1 < value);
        if slot > 0 {
            prev[i] = Some(tails[slot - 1]);
        }
        if slot == tails.len() {
            tails.push(i);
        } else {
            tails[slot] = i;
        }
    }
    let mut result = Vec::new();
    let mut cursor = tails.last().copied();
    while let Some(i) = cursor {
        result.push(pairs[i]);
        cursor = prev[i];
    }
    result.reverse();
    result
}

fn histogram(old: &[Line<'_>], new: &[Line<'_>], mode: Whitespace) -> Vec<Op> {
    let mut old_count = HashMap::<(Vec<u8>, bool), usize>::new();
    let mut new_count = HashMap::<(Vec<u8>, bool), usize>::new();
    for line in old {
        *old_count.entry(comparison_key(line, mode)).or_default() += 1;
    }
    for line in new {
        *new_count.entry(comparison_key(line, mode)).or_default() += 1;
    }
    if old_count
        .iter()
        .any(|(key, count)| *count == 1 && new_count.get(key) == Some(&1))
    {
        patience(old, new, mode)
    } else {
        histogram_range(old, new, mode, 0, old.len(), 0, new.len())
    }
}

fn histogram_range(
    old: &[Line<'_>],
    new: &[Line<'_>],
    mode: Whitespace,
    os: usize,
    oe: usize,
    ns: usize,
    ne: usize,
) -> Vec<Op> {
    if os == oe {
        return (ns..ne).map(Op::Insert).collect();
    }
    if ns == ne {
        return (os..oe).map(Op::Delete).collect();
    }
    let mut old_positions: HashMap<(Vec<u8>, bool), Vec<usize>> = HashMap::new();
    let mut new_positions: HashMap<(Vec<u8>, bool), Vec<usize>> = HashMap::new();
    for (i, line) in old.iter().enumerate().take(oe).skip(os) {
        old_positions
            .entry(comparison_key(line, mode))
            .or_default()
            .push(i);
    }
    for (j, line) in new.iter().enumerate().take(ne).skip(ns) {
        new_positions
            .entry(comparison_key(line, mode))
            .or_default()
            .push(j);
    }
    let mut best: Option<(usize, usize, usize, usize, usize)> = None;
    for (key, old_pos) in &old_positions {
        let Some(new_pos) = new_positions.get(key) else {
            continue;
        };
        if old_pos.len().min(new_pos.len()) > 64 {
            continue;
        }
        for &i in old_pos {
            for &j in new_pos {
                let mut left = 0;
                while i > os + left
                    && j > ns + left
                    && same(&old[i - left - 1], &new[j - left - 1], mode)
                {
                    left += 1;
                }
                let mut right = 1;
                while i + right < oe
                    && j + right < ne
                    && same(&old[i + right], &new[j + right], mode)
                {
                    right += 1;
                }
                let len = left + right;
                let freq = old_pos.len().max(new_pos.len());
                let old_start = i - left;
                let new_start = j - left;
                let diagonal = old_start.abs_diff(new_start);
                if best.is_none_or(|(bi, bj, bl, bf, bd)| {
                    freq < bf
                        || (freq == bf
                            && (diagonal < bd
                                || (diagonal == bd
                                    && ((old_start, new_start) < (bi, bj)
                                        || ((old_start, new_start) == (bi, bj) && len > bl)))))
                }) {
                    best = Some((old_start, new_start, len, freq, diagonal));
                }
            }
        }
    }
    let Some((ai, aj, len, _, _)) = best else {
        return myers(&old[os..oe], &new[ns..ne], mode)
            .into_iter()
            .map(|op| shift_op(op, os, ns))
            .collect();
    };
    let mut out = histogram_range(old, new, mode, os, ai, ns, aj);
    out.extend((0..len).map(|k| Op::Equal(ai + k, aj + k)));
    out.extend(histogram_range(old, new, mode, ai + len, oe, aj + len, ne));
    out
}

fn anchored(old: &[Line<'_>], new: &[Line<'_>], mode: Whitespace, prefixes: &[Vec<u8>]) -> Vec<Op> {
    if prefixes.is_empty() {
        return patience(old, new, mode);
    }
    let mut old_counts: HashMap<(Vec<u8>, bool), (usize, usize, bool)> = HashMap::new();
    let mut new_counts: HashMap<(Vec<u8>, bool), (usize, usize, bool)> = HashMap::new();
    for (i, line) in old.iter().enumerate() {
        let key = comparison_key(line, mode);
        let entry = old_counts
            .entry(key)
            .or_insert((0, i, starts_with_any(line.bytes, prefixes)));
        entry.0 += 1;
    }
    for (i, line) in new.iter().enumerate() {
        let key = comparison_key(line, mode);
        let entry = new_counts
            .entry(key)
            .or_insert((0, i, starts_with_any(line.bytes, prefixes)));
        entry.0 += 1;
    }
    let mut pairs = Vec::new();
    for (key, &(oc, i, anchored_old)) in &old_counts {
        if !anchored_old || oc != 1 {
            continue;
        }
        if let Some(&(nc, j, anchored_new)) = new_counts.get(key)
            && nc == 1
            && anchored_new
        {
            pairs.push((i, j));
        }
    }
    pairs.sort_unstable_by_key(|p| p.0);
    let anchors = longest_increasing_anchors(&pairs);
    if anchors.is_empty() {
        return patience(old, new, mode);
    }
    let mut out = Vec::new();
    let (mut oi, mut nj) = (0, 0);
    for (i, j) in anchors {
        out.extend(patience_range(old, new, mode, oi, i, nj, j));
        out.push(Op::Equal(i, j));
        oi = i + 1;
        nj = j + 1;
    }
    out.extend(patience_range(old, new, mode, oi, old.len(), nj, new.len()));
    out
}

fn starts_with_any(line: &[u8], prefixes: &[Vec<u8>]) -> bool {
    prefixes.iter().any(|prefix| line.starts_with(prefix))
}

fn shift_op(op: Op, old: usize, new: usize) -> Op {
    match op {
        Op::Equal(i, j) => Op::Equal(i + old, j + new),
        Op::Delete(i) => Op::Delete(i + old),
        Op::Insert(j) => Op::Insert(j + new),
    }
}

fn suppress_ignored_changes(
    ops: &mut Vec<Op>,
    old: &[Line<'_>],
    new: &[Line<'_>],
    options: &DiffOptions,
) {
    if !options.ignore_blank_lines && options.ignore_matching_lines.is_empty() {
        return;
    }
    let mut i = 0;
    while i < ops.len() {
        if matches!(ops[i], Op::Equal(..)) {
            i += 1;
            continue;
        }
        let start = i;
        while i < ops.len() && !matches!(ops[i], Op::Equal(..)) {
            i += 1;
        }
        let block = &ops[start..i];
        let dels: Vec<_> = block
            .iter()
            .filter_map(|op| {
                if let Op::Delete(n) = op {
                    Some(*n)
                } else {
                    None
                }
            })
            .collect();
        let adds: Vec<_> = block
            .iter()
            .filter_map(|op| {
                if let Op::Insert(n) = op {
                    Some(*n)
                } else {
                    None
                }
            })
            .collect();
        let ignored_line = |line: &Line<'_>| {
            let blank = line.bytes.is_empty();
            (options.ignore_blank_lines && blank)
                || options
                    .ignore_matching_lines
                    .iter()
                    .any(|regex| regex_matches(regex, line.bytes))
        };
        if dels.iter().all(|&n| ignored_line(&old[n]))
            && adds.iter().all(|&n| ignored_line(&new[n]))
        {
            let replacement = dels
                .iter()
                .copied()
                .zip(adds.iter().copied())
                .map(|(a, b)| Op::Equal(a, b))
                .collect::<Vec<_>>();
            ops.splice(start..i, replacement.iter().copied());
            i = start + replacement.len();
        }
    }
}

// A compact POSIX-ERE subset matcher. It intentionally works on bytes, which
// is sufficient for line filtering and avoids imposing a UTF-8 requirement.
#[derive(Clone)]
enum Atom {
    Literal(u8),
    Any,
    Class(Vec<(u8, u8)>, bool),
    Start,
    End,
    Group(Vec<Vec<Piece>>),
}
#[derive(Clone, Copy, PartialEq, Eq)]
enum Repeat {
    One,
    ZeroOrMore,
    OneOrMore,
    ZeroOrOne,
}
#[derive(Clone)]
struct Piece {
    atom: Atom,
    repeat: Repeat,
}

fn regex_matches(pattern: &[u8], text: &[u8]) -> bool {
    let mut parser = RegexParser {
        bytes: pattern,
        at: 0,
    };
    let expr = match parser.expression(None) {
        Some(e) if parser.at == pattern.len() => e,
        _ => return false,
    };
    for start in 0..=text.len() {
        if matches_expr(&expr, text, start)
            .iter()
            .any(|&end| end <= text.len())
        {
            return true;
        }
    }
    false
}

struct RegexParser<'a> {
    bytes: &'a [u8],
    at: usize,
}
impl RegexParser<'_> {
    fn expression(&mut self, closing: Option<u8>) -> Option<Vec<Vec<Piece>>> {
        let mut alternatives = vec![Vec::new()];
        while self.at < self.bytes.len() {
            let byte = self.bytes[self.at];
            if Some(byte) == closing || byte == b'|' {
                break;
            }
            self.at += 1;
            let atom = match byte {
                b'(' => {
                    let e = self.expression(Some(b')'))?;
                    if self.bytes.get(self.at) != Some(&b')') {
                        return None;
                    }
                    self.at += 1;
                    Atom::Group(e)
                }
                b'[' => self.class()?,
                b'.' => Atom::Any,
                b'^' if alternatives.last().is_some_and(Vec::is_empty) => Atom::Start,
                b'$' if self.at == self.bytes.len()
                    || self.bytes.get(self.at) == Some(&b'|')
                    || self.bytes.get(self.at) == closing.as_ref() =>
                {
                    Atom::End
                }
                b'\\' if self.at < self.bytes.len() => {
                    let escaped = self.bytes[self.at];
                    self.at += 1;
                    Atom::Literal(escaped)
                }
                b'*' | b'+' | b'?' => return None,
                _ => Atom::Literal(byte),
            };
            let repeat = match self.bytes.get(self.at) {
                Some(b'*') => {
                    self.at += 1;
                    Repeat::ZeroOrMore
                }
                Some(b'+') => {
                    self.at += 1;
                    Repeat::OneOrMore
                }
                Some(b'?') => {
                    self.at += 1;
                    Repeat::ZeroOrOne
                }
                _ => Repeat::One,
            };
            alternatives.last_mut()?.push(Piece { atom, repeat });
            if self.bytes.get(self.at) == Some(&b'|') {
                self.at += 1;
                alternatives.push(Vec::new());
            }
        }
        Some(alternatives)
    }

    fn class(&mut self) -> Option<Atom> {
        let negated = if self.bytes.get(self.at) == Some(&b'^') {
            self.at += 1;
            true
        } else {
            false
        };
        let mut ranges = Vec::new();
        let mut first = true;
        while self.at < self.bytes.len() {
            if self.bytes[self.at] == b']' && !first {
                self.at += 1;
                return Some(Atom::Class(ranges, negated));
            }
            first = false;
            if self.bytes[self.at] == b'[' && self.bytes.get(self.at + 1) == Some(&b':') {
                let rest = &self.bytes[self.at + 2..];
                let end = rest.windows(2).position(|w| w == b":]")? + self.at + 2;
                let class = &self.bytes[self.at + 2..end];
                match class {
                    b"space" => ranges.extend([(b'\t', b'\r'), (b' ', b' ')]),
                    b"digit" => ranges.push((b'0', b'9')),
                    b"alpha" => ranges.extend([(b'A', b'Z'), (b'a', b'z')]),
                    b"alnum" => ranges.extend([(b'0', b'9'), (b'A', b'Z'), (b'a', b'z')]),
                    b"lower" => ranges.push((b'a', b'z')),
                    b"upper" => ranges.push((b'A', b'Z')),
                    _ => return None,
                }
                self.at = end + 2;
                continue;
            }
            let start = self.bytes[self.at];
            self.at += 1;
            if self.bytes.get(self.at) == Some(&b'-')
                && self.bytes.get(self.at + 1).is_some_and(|b| *b != b']')
            {
                self.at += 1;
                let end = self.bytes[self.at];
                self.at += 1;
                ranges.push((start.min(end), start.max(end)));
            } else {
                ranges.push((start, start));
            }
        }
        None
    }
}

fn matches_expr(expr: &[Vec<Piece>], text: &[u8], start: usize) -> Vec<usize> {
    let mut results = Vec::new();
    for seq in expr {
        results.extend(matches_seq(seq, 0, text, start));
    }
    results
}
fn matches_seq(seq: &[Piece], at: usize, text: &[u8], pos: usize) -> Vec<usize> {
    if at == seq.len() {
        return vec![pos];
    }
    let piece = &seq[at];
    let mut positions = vec![pos];
    let limit = match piece.repeat {
        Repeat::One | Repeat::ZeroOrOne => 1,
        _ => text.len() + 1,
    };
    let min = if matches!(piece.repeat, Repeat::One | Repeat::OneOrMore) {
        1
    } else {
        0
    };
    let mut repeated = Vec::new();
    for count in 0..=limit {
        if count >= min {
            for &p in &positions {
                repeated.extend(matches_seq(seq, at + 1, text, p));
            }
        }
        if count == limit {
            break;
        }
        let mut next = Vec::new();
        for &p in &positions {
            next.extend(atom_ends(&piece.atom, text, p));
        }
        next.sort_unstable();
        next.dedup();
        if next.is_empty() {
            break;
        }
        positions = next;
    }
    repeated
}
fn atom_ends(atom: &Atom, text: &[u8], pos: usize) -> Vec<usize> {
    match atom {
        Atom::Start => {
            if pos == 0 {
                vec![pos]
            } else {
                Vec::new()
            }
        }
        Atom::End => {
            if pos == text.len() {
                vec![pos]
            } else {
                Vec::new()
            }
        }
        Atom::Literal(b) => {
            if text.get(pos) == Some(b) {
                vec![pos + 1]
            } else {
                Vec::new()
            }
        }
        Atom::Any => {
            if pos < text.len() {
                vec![pos + 1]
            } else {
                Vec::new()
            }
        }
        Atom::Class(ranges, negated) => {
            if let Some(&b) = text.get(pos) {
                let has = ranges.iter().any(|&(a, z)| (a..=z).contains(&b));
                if has != *negated {
                    vec![pos + 1]
                } else {
                    Vec::new()
                }
            } else {
                Vec::new()
            }
        }
        Atom::Group(expr) => matches_expr(expr, text, pos),
    }
}

fn normalize_change_order(ops: &mut [Op]) {
    let mut start = 0;
    while start < ops.len() {
        if matches!(ops[start], Op::Equal(..)) {
            start += 1;
            continue;
        }
        let mut end = start + 1;
        while end < ops.len() && !matches!(ops[end], Op::Equal(..)) {
            end += 1;
        }
        ops[start..end].sort_by_key(|op| if matches!(op, Op::Delete(_)) { 0 } else { 1 });
        start = end;
    }
}

fn render(
    ops: &[Op],
    old: &[Line<'_>],
    new: &[Line<'_>],
    options: &DiffOptions,
) -> (Vec<u8>, usize, usize) {
    let insertions = ops.iter().filter(|op| matches!(op, Op::Insert(_))).count();
    let deletions = ops.iter().filter(|op| matches!(op, Op::Delete(_))).count();
    let mut groups = Vec::<(usize, usize)>::new();
    let mut i = 0;
    while i < ops.len() {
        if matches!(ops[i], Op::Equal(..)) {
            i += 1;
            continue;
        }
        let begin = i;
        while i < ops.len() && !matches!(ops[i], Op::Equal(..)) {
            i += 1;
        }
        let mut start = begin.saturating_sub(options.context);
        let mut end = (i + options.context).min(ops.len());
        if options.function_context {
            let mut p = begin;
            while p > 0 {
                p -= 1;
                if let Some(line) = old_line_for_op(ops[p], old)
                    && is_funcname(line.bytes, options.function_pattern.as_deref())
                {
                    start = p;
                    break;
                }
            }
            let mut p = i;
            while p < ops.len() {
                if let Some(line) = old_line_for_op(ops[p], old)
                    && is_funcname(line.bytes, options.function_pattern.as_deref())
                {
                    end = p + 1;
                    break;
                }
                p += 1;
            }
        }
        if let Some((_, last_end)) = groups.last_mut() {
            let gap = start.saturating_sub(*last_end);
            if gap <= options.inter_hunk_context {
                *last_end = end;
                continue;
            }
        }
        groups.push((start, end));
    }
    let mut out = Vec::new();
    for (start, end) in groups {
        let chunk = &ops[start..end];
        let (old_before, new_before) = cursors_before(ops, start);
        let (old_start, old_count, new_start, new_count) = ranges(chunk, old_before, new_before);
        out.extend_from_slice(b"@@ -");
        append_range(&mut out, old_start, old_count);
        out.extend_from_slice(b" +");
        append_range(&mut out, new_start, new_count);
        out.extend_from_slice(b" @@");
        if !options.function_context
            && let Some(name) = function_name(ops, start, old, options.function_pattern.as_deref())
            && !name.is_empty()
        {
            out.push(b' ');
            out.extend_from_slice(name);
        }
        out.push(b'\n');
        for op in chunk {
            match *op {
                Op::Equal(_i, j) => emit_line(&mut out, b' ', new[j]),
                Op::Delete(i) => emit_line(&mut out, b'-', old[i]),
                Op::Insert(i) => emit_line(&mut out, b'+', new[i]),
            }
        }
    }
    (out, insertions, deletions)
}

fn cursors_before(ops: &[Op], end: usize) -> (usize, usize) {
    let (mut old, mut new) = (0, 0);
    for op in &ops[..end] {
        match *op {
            Op::Equal(i, j) => {
                old = i + 1;
                new = j + 1;
            }
            Op::Delete(i) => old = i + 1,
            Op::Insert(j) => new = j + 1,
        }
    }
    (old, new)
}

fn ranges(ops: &[Op], old_before: usize, new_before: usize) -> (usize, usize, usize, usize) {
    let mut old_count = 0;
    let mut new_count = 0;
    let (mut first_old, mut first_new) = (None, None);
    for op in ops {
        match *op {
            Op::Equal(i, j) => {
                first_old.get_or_insert(i);
                first_new.get_or_insert(j);
                old_count += 1;
                new_count += 1;
            }
            Op::Delete(i) => {
                first_old.get_or_insert(i);
                old_count += 1;
            }
            Op::Insert(j) => {
                first_new.get_or_insert(j);
                new_count += 1;
            }
        }
    }
    let old_start = if old_count == 0 {
        old_before
    } else {
        first_old.unwrap_or(old_before) + 1
    };
    let new_start = if new_count == 0 {
        new_before
    } else {
        first_new.unwrap_or(new_before) + 1
    };
    (old_start, old_count, new_start, new_count)
}

fn append_range(out: &mut Vec<u8>, start: usize, count: usize) {
    out.extend_from_slice(start.to_string().as_bytes());
    if count != 1 {
        out.push(b',');
        out.extend_from_slice(count.to_string().as_bytes());
    }
}
fn emit_line(out: &mut Vec<u8>, prefix: u8, line: Line<'_>) {
    out.push(prefix);
    out.extend_from_slice(line.bytes);
    if line.terminated {
        out.push(b'\n');
    } else {
        out.extend_from_slice(b"\n\\ No newline at end of file\n");
    }
}
fn old_line_for_op<'a>(op: Op, old: &'a [Line<'a>]) -> Option<&'a Line<'a>> {
    match op {
        Op::Equal(i, _) | Op::Delete(i) => old.get(i),
        Op::Insert(_) => None,
    }
}
fn is_funcname(line: &[u8], pattern: Option<&[u8]>) -> bool {
    pattern.map_or_else(
        || matches!(line.first(), Some(b'A'..=b'Z' | b'a'..=b'z' | b'_' | b'$')),
        |pattern| regex_matches(pattern, line),
    )
}
fn function_name<'a>(
    ops: &[Op],
    start: usize,
    old: &'a [Line<'a>],
    pattern: Option<&[u8]>,
) -> Option<&'a [u8]> {
    let line = (0..start.min(ops.len())).rev().find_map(|i| {
        old_line_for_op(ops[i], old).filter(|line| is_funcname(line.bytes, pattern))
    })?;
    let bytes = &line.bytes[..line.bytes.len().min(80)];
    let bytes = match std::str::from_utf8(bytes) {
        Ok(_) => bytes,
        Err(error) => &bytes[..error.valid_up_to()],
    };
    let end = bytes
        .iter()
        .rposition(|b| !is_space(*b))
        .map_or(0, |i| i + 1);
    Some(&bytes[..end])
}
