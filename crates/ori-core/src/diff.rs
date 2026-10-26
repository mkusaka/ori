//! Byte-oriented line diffing and unified patch generation.
//!
//! This module deliberately has no dependency on Git or process execution. It
//! operates on blob contents and reports the textual patch body plus change
//! counts; path and extended-header formatting belong to callers.

use std::collections::HashMap;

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
    edit_ranges_with_limit(old, new, options, None)
}

/// Return blame edit ranges while bounding Myers trace memory. Oversized diff
/// regions are split around unique patience anchors before using a coarse
/// fallback for any remaining pathological region.
pub fn edit_ranges_for_blame(
    old: &[u8],
    new: &[u8],
    options: &DiffOptions,
) -> Option<Vec<EditRange>> {
    edit_ranges_with_limit(old, new, options, Some(256 * 1024 * 1024))
}

fn edit_ranges_with_limit(
    old: &[u8],
    new: &[u8],
    options: &DiffOptions,
    trace_limit: Option<usize>,
) -> Option<Vec<EditRange>> {
    let (_, _, ops) = compute_ops_inner(old, new, options, trace_limit)?;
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
    compute_ops_inner(old, new, options, None)
}

fn compute_ops_inner<'a>(
    old: &'a [u8],
    new: &'a [u8],
    options: &DiffOptions,
    trace_limit: Option<usize>,
) -> Option<(Vec<Line<'a>>, Vec<Line<'a>>, Vec<Op>)> {
    if old[..old.len().min(8_000)].contains(&0) || new[..new.len().min(8_000)].contains(&0) {
        return None;
    }
    let old_lines = lines(old);
    let new_lines = lines(new);
    let mut ops = match &options.algorithm {
        Algorithm::Myers => {
            if options.indent_heuristic
                && (has_repeated_lines(&old_lines, options.whitespace)
                    || has_repeated_lines(&new_lines, options.whitespace))
            {
                minimal(&old_lines, &new_lines, options.whitespace)
            } else if let Some(limit) = trace_limit {
                myers_with_limit(&old_lines, &new_lines, options.whitespace, Some(limit))
                    .unwrap_or_else(|| {
                        patience_bounded(&old_lines, &new_lines, options.whitespace, limit)
                    })
            } else {
                myers(&old_lines, &new_lines, options.whitespace)
            }
        }
        Algorithm::Minimal => minimal(&old_lines, &new_lines, options.whitespace),
        Algorithm::Patience => patience(&old_lines, &new_lines, options.whitespace),
        Algorithm::Histogram => histogram(&old_lines, &new_lines, options.whitespace),
        Algorithm::Anchored(prefixes) => {
            anchored(&old_lines, &new_lines, options.whitespace, prefixes)
        }
    };
    suppress_ignored_changes(&mut ops, &old_lines, &new_lines, options);
    normalize_change_order(&mut ops);
    if options.indent_heuristic {
        compact_ops(&mut ops, &old_lines, &new_lines, options.whitespace);
    }
    Some((old_lines, new_lines, ops))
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

fn has_repeated_lines(lines: &[Line<'_>], mode: Whitespace) -> bool {
    let mut seen = HashMap::new();
    lines.iter().any(|line| {
        let count = seen.entry(comparison_key(line, mode)).or_insert(0usize);
        *count += 1;
        *count > 1
    })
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

fn minimal(old: &[Line<'_>], new: &[Line<'_>], mode: Whitespace) -> Vec<Op> {
    let n = old.len();
    let m = new.len();
    if n.saturating_mul(m) > 4_000_000 {
        return myers(old, new, mode);
    }
    let mut lcs = vec![vec![0usize; m + 1]; n + 1];
    for i in (0..n).rev() {
        for j in (0..m).rev() {
            lcs[i][j] = if same(&old[i], &new[j], mode) {
                lcs[i + 1][j + 1] + 1
            } else {
                lcs[i + 1][j].max(lcs[i][j + 1])
            };
        }
    }
    let mut i = 0;
    let mut j = 0;
    let mut out = Vec::with_capacity(n + m);
    while i < n || j < m {
        if i < n && j < m && same(&old[i], &new[j], mode) {
            let old_occurs_later = old[i + 1..].iter().any(|line| same(line, &old[i], mode));
            if !old_occurs_later && j + 1 < m && lcs[i][j + 1] == lcs[i][j] {
                out.push(Op::Insert(j));
                j += 1;
            } else {
                out.push(Op::Equal(i, j));
                i += 1;
                j += 1;
            }
        } else if i < n && (j == m || lcs[i + 1][j] > lcs[i][j + 1]) {
            out.push(Op::Delete(i));
            i += 1;
        } else if j < m {
            out.push(Op::Insert(j));
            j += 1;
        } else {
            out.push(Op::Delete(i));
            i += 1;
        }
    }
    out
}

fn myers(old: &[Line<'_>], new: &[Line<'_>], mode: Whitespace) -> Vec<Op> {
    myers_with_limit(old, new, mode, None).expect("unbounded Myers diff cannot hit a trace limit")
}

fn myers_with_limit(
    old: &[Line<'_>],
    new: &[Line<'_>],
    mode: Whitespace,
    trace_limit: Option<usize>,
) -> Option<Vec<Op>> {
    let n = old.len();
    let m = new.len();
    if n == 0 {
        return Some((0..m).map(Op::Insert).collect());
    }
    if m == 0 {
        return Some((0..n).map(Op::Delete).collect());
    }
    let max = n + m;
    let mut trace = Vec::<isize>::new();
    let mut trace_entries = 0usize;
    let mut distance = 0;
    'search: for d in 0..=max {
        let di = d as isize;
        let previous_start = trace_entries.saturating_sub(d);
        let previous_offset = d.saturating_sub(1) as isize;
        let mut found = false;
        for k in (-di..=di).step_by(2) {
            let mut x = if d == 0 {
                0
            } else if k == -di
                || (k != di
                    && trace[previous_start + ((previous_offset + k - 1) / 2) as usize]
                        < trace[previous_start + ((previous_offset + k + 1) / 2) as usize])
            {
                trace[previous_start + ((previous_offset + k + 1) / 2) as usize]
            } else {
                trace[previous_start + ((previous_offset + k - 1) / 2) as usize] + 1
            };
            let mut y = x - k;
            while x < n as isize && y < m as isize && same(&old[x as usize], &new[y as usize], mode)
            {
                x += 1;
                y += 1;
            }
            trace.push(x);
            if x >= n as isize && y >= m as isize {
                distance = d;
                found = true;
                break;
            }
        }
        let entries = trace.len();
        if trace_limit
            .is_some_and(|limit| entries.saturating_mul(std::mem::size_of::<isize>()) > limit)
        {
            return None;
        }
        trace_entries = entries;
        if found {
            break 'search;
        }
    }
    Some(backtrack(&trace, distance, n, m))
}

fn backtrack(trace: &[isize], distance: usize, n: usize, m: usize) -> Vec<Op> {
    let mut x = n as isize;
    let mut y = m as isize;
    let mut reversed = Vec::with_capacity(n + m);
    for d in (1..=distance).rev() {
        let previous_start = d * (d - 1) / 2;
        let previous_offset = (d - 1) as isize;
        let k = x - y;
        let di = d as isize;
        let prev_k = if k == -di
            || (k != di
                && trace[previous_start + ((previous_offset + k - 1) / 2) as usize]
                    < trace[previous_start + ((previous_offset + k + 1) / 2) as usize])
        {
            k + 1
        } else {
            k - 1
        };
        let prev_x = trace[previous_start + ((previous_offset + prev_k) / 2) as usize];
        let prev_y = prev_x - prev_k;
        while x > prev_x && y > prev_y {
            x -= 1;
            y -= 1;
            reversed.push(Op::Equal(x as usize, y as usize));
        }
        if x == prev_x {
            y -= 1;
            reversed.push(Op::Insert(y as usize));
        } else {
            x -= 1;
            reversed.push(Op::Delete(x as usize));
        }
    }
    while x > 0 && y > 0 {
        x -= 1;
        y -= 1;
        reversed.push(Op::Equal(x as usize, y as usize));
    }
    while x > 0 {
        x -= 1;
        reversed.push(Op::Delete(x as usize));
    }
    while y > 0 {
        y -= 1;
        reversed.push(Op::Insert(y as usize));
    }
    reversed.reverse();
    reversed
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

fn patience_bounded(old: &[Line<'_>], new: &[Line<'_>], mode: Whitespace, limit: usize) -> Vec<Op> {
    patience_bounded_range(old, new, mode, 0, old.len(), 0, new.len(), limit)
}

#[allow(clippy::too_many_arguments)]
fn patience_bounded_range(
    old: &[Line<'_>],
    new: &[Line<'_>],
    mode: Whitespace,
    old_start: usize,
    old_end: usize,
    new_start: usize,
    new_end: usize,
    limit: usize,
) -> Vec<Op> {
    if old_start == old_end {
        return (new_start..new_end).map(Op::Insert).collect();
    }
    if new_start == new_end {
        return (old_start..old_end).map(Op::Delete).collect();
    }
    let mut old_counts = HashMap::<(Vec<u8>, bool), (usize, usize)>::new();
    let mut new_counts = HashMap::<(Vec<u8>, bool), (usize, usize)>::new();
    for (index, line) in old.iter().enumerate().take(old_end).skip(old_start) {
        let entry = old_counts
            .entry(comparison_key(line, mode))
            .or_insert((0, index));
        entry.0 += 1;
    }
    for (index, line) in new.iter().enumerate().take(new_end).skip(new_start) {
        let entry = new_counts
            .entry(comparison_key(line, mode))
            .or_insert((0, index));
        entry.0 += 1;
    }
    let mut candidates = Vec::new();
    for (key, &(old_count, old_index)) in &old_counts {
        if old_count == 1
            && let Some(&(new_count, new_index)) = new_counts.get(key)
            && new_count == 1
        {
            candidates.push((old_index, new_index));
        }
    }
    candidates.sort_unstable_by_key(|&(old_index, _)| old_index);
    let anchors = longest_increasing_anchors(&candidates);
    if anchors.is_empty() {
        let old_slice = &old[old_start..old_end];
        let new_slice = &new[new_start..new_end];
        return myers_with_limit(old_slice, new_slice, mode, Some(limit))
            .unwrap_or_else(|| coarse_diff(old_slice, new_slice, mode))
            .into_iter()
            .map(|op| shift_op(op, old_start, new_start))
            .collect();
    }
    let mut out = Vec::new();
    let (mut old_cursor, mut new_cursor) = (old_start, new_start);
    for (old_anchor, new_anchor) in anchors {
        out.extend(patience_bounded_range(
            old, new, mode, old_cursor, old_anchor, new_cursor, new_anchor, limit,
        ));
        out.push(Op::Equal(old_anchor, new_anchor));
        old_cursor = old_anchor + 1;
        new_cursor = new_anchor + 1;
    }
    out.extend(patience_bounded_range(
        old, new, mode, old_cursor, old_end, new_cursor, new_end, limit,
    ));
    out
}

fn coarse_diff(old: &[Line<'_>], new: &[Line<'_>], mode: Whitespace) -> Vec<Op> {
    let mut prefix = 0;
    while prefix < old.len() && prefix < new.len() && same(&old[prefix], &new[prefix], mode) {
        prefix += 1;
    }
    let mut suffix = 0;
    while suffix < old.len() - prefix
        && suffix < new.len() - prefix
        && same(
            &old[old.len() - suffix - 1],
            &new[new.len() - suffix - 1],
            mode,
        )
    {
        suffix += 1;
    }
    let mut ops = (0..prefix)
        .map(|index| Op::Equal(index, index))
        .collect::<Vec<_>>();
    ops.extend((prefix..old.len() - suffix).map(Op::Delete));
    ops.extend((prefix..new.len() - suffix).map(Op::Insert));
    ops.extend(
        (0..suffix)
            .map(|offset| Op::Equal(old.len() - suffix + offset, new.len() - suffix + offset)),
    );
    ops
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

fn compact_ops(ops: &mut Vec<Op>, old: &[Line<'_>], new: &[Line<'_>], mode: Whitespace) {
    // When a block is duplicated next to a blank-line boundary, move the
    // common boundary across that separator. This is the characteristic
    // indentation/blank-line slide used to avoid showing a change after a
    // visually complete block when it reads more naturally before it.
    let mut at = 0;
    while at < ops.len() {
        if !matches!(ops[at], Op::Insert(_)) {
            at += 1;
            continue;
        }
        let insert_end = (at..ops.len())
            .find(|&i| !matches!(ops[i], Op::Insert(_)))
            .unwrap_or(ops.len());
        let equal_end = (insert_end..ops.len())
            .find(|&i| !matches!(ops[i], Op::Equal(..)))
            .unwrap_or(ops.len());
        let matched_end = (insert_end + (insert_end - at)).min(equal_end);
        let inserted = &ops[at..insert_end];
        let matched = &ops[insert_end..matched_end];
        if inserted.is_empty() || inserted.len() != matched.len() {
            at = insert_end.max(at + 1);
            continue;
        }
        let same_block = inserted.iter().zip(matched).all(|(add, equal)| {
            let (Op::Insert(n), Op::Equal(_, m)) = (*add, *equal) else {
                return false;
            };
            same(&new[n], &new[m], mode)
                && same(
                    &old[match *equal {
                        Op::Equal(o, _) => o,
                        _ => unreachable!(),
                    }],
                    &new[m],
                    mode,
                )
        });
        let split = matched
            .iter()
            .position(|op| match *op {
                Op::Equal(_, j) => new[j].bytes.iter().all(|b| is_space(*b)),
                _ => false,
            })
            .map(|i| i + 1);
        let Some(split) = split.filter(|_| same_block) else {
            at = matched_end.max(at + 1);
            continue;
        };
        let insert_ids: Vec<_> = inserted
            .iter()
            .filter_map(|op| {
                if let Op::Insert(j) = *op {
                    Some(j)
                } else {
                    None
                }
            })
            .collect();
        let equal_ids: Vec<_> = matched
            .iter()
            .filter_map(|op| {
                if let Op::Equal(i, j) = *op {
                    Some((i, j))
                } else {
                    None
                }
            })
            .collect();
        let mut replacement = Vec::with_capacity(inserted.len() + matched.len());
        replacement.extend((0..split).map(|i| Op::Equal(equal_ids[i].0, insert_ids[i])));
        replacement.extend(insert_ids[split..].iter().copied().map(Op::Insert));
        replacement.extend(equal_ids[..split].iter().map(|&(_, j)| Op::Insert(j)));
        replacement.extend(equal_ids[split..].iter().map(|&(i, j)| Op::Equal(i, j)));
        let consumed = inserted.len() + matched.len();
        ops.splice(at..matched_end, replacement);
        at += consumed;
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
    let end = line
        .bytes
        .iter()
        .rposition(|b| !is_space(*b))
        .map_or(0, |i| i + 1);
    Some(&line.bytes[..end])
}
