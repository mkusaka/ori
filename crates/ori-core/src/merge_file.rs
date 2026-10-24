//! Byte-oriented three-way file merging.
//!
//! Inputs and labels are raw bytes. Changed line ranges are obtained from the
//! same diff engine as [`crate::diff`], then combined against the common base.

use crate::diff::{self, DiffOptions, EditRange};
use crate::{Error, Result};

/// The conflict-marker format used for unresolved conflicts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ConflictStyle {
    /// `<<<<<<<`, `=======`, and `>>>>>>>` sections.
    #[default]
    Merge,
    /// Include the original base section between `|||||||` and `=======`.
    Diff3,
    /// Like diff3, but move common leading and trailing side lines outside the
    /// conflict block.
    ZDiff3,
}

/// Conflict resolution policy.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Favor {
    /// Leave conflicts marked in the output.
    #[default]
    Normal,
    /// Resolve conflicting regions in favor of the current (ours) input.
    Ours,
    /// Resolve conflicting regions in favor of the other (theirs) input.
    Theirs,
    /// Resolve conflicting regions by concatenating both sides.
    Union,
}

/// Options for a three-way content merge.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MergeOptions {
    /// Conflict marker layout.
    pub style: ConflictStyle,
    /// Which side to favor when edits conflict.
    pub favor: Favor,
    /// Number of repeated marker characters. Git's default is seven.
    pub marker_size: usize,
    /// Labels in current, base, and other order.
    pub labels: [Vec<u8>; 3],
    /// Line diff settings used to find changes on both sides.
    pub diff: DiffOptions,
}

impl Default for MergeOptions {
    fn default() -> Self {
        Self {
            style: ConflictStyle::Merge,
            favor: Favor::Normal,
            marker_size: 7,
            labels: [b"ours".to_vec(), b"base".to_vec(), b"theirs".to_vec()],
            diff: DiffOptions::default(),
        }
    }
}

/// Merged bytes and the number of unresolved conflict regions.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MergeResult {
    pub content: Vec<u8>,
    pub conflicts: usize,
}

impl MergeResult {
    /// The `git merge-file` status: the conflict count, capped at 127.
    pub fn exit_code(&self) -> i32 {
        self.conflicts.min(127) as i32
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Line<'a> {
    bytes: &'a [u8],
    terminated: bool,
}

#[derive(Debug, Clone, Copy)]
struct TaggedEdit {
    range: EditRange,
    side: Side,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Side {
    Ours,
    Theirs,
}

#[derive(Debug, Default)]
struct Cluster {
    start: usize,
    end: usize,
    ours: Vec<EditRange>,
    theirs: Vec<EditRange>,
}

/// Merge `ours` and `theirs`, using `base` as their common ancestor.
///
/// Binary inputs are returned as Git-style errors; ordinary text conflicts
/// are represented in the output and counted in the
/// result. The exit status is available through [`MergeResult::exit_code`].
pub fn merge_file(
    ours: &[u8],
    base: &[u8],
    theirs: &[u8],
    options: &MergeOptions,
) -> Result<MergeResult> {
    if ours.contains(&0) || base.contains(&0) || theirs.contains(&0) {
        let ours_label = String::from_utf8_lossy(&options.labels[0]);
        let theirs_label = String::from_utf8_lossy(&options.labels[2]);
        return Err(Error::Exit(
            -1,
            format!("error: Cannot merge binary files: {ours_label} and {theirs_label}\n"),
        ));
    }

    let ours_lines = lines(ours);
    let base_lines = lines(base);
    let theirs_lines = lines(theirs);
    let ours_edits = diff::edit_ranges(base, ours, &options.diff)
        .ok_or_else(|| Error::fatal("binary diff input"))?;
    let theirs_edits = diff::edit_ranges(base, theirs, &options.diff)
        .ok_or_else(|| Error::fatal("binary diff input"))?;
    let clusters = clusters(&ours_edits, &theirs_edits, options.style);

    let mut output = Vec::new();
    let mut conflict_count = 0usize;
    let (mut base_cursor, mut ours_cursor, mut theirs_cursor) = (0, 0, 0);

    for cluster in clusters {
        let unchanged = cluster.start - base_cursor;
        append_lines(
            &mut output,
            &ours_lines[ours_cursor..ours_cursor + unchanged],
        );
        ours_cursor += unchanged;
        theirs_cursor += unchanged;

        let (ours_region, ours_end) = side_region(
            &ours_lines,
            &cluster.ours,
            cluster.start,
            cluster.end,
            ours_cursor,
        );
        let (theirs_region, theirs_end) = side_region(
            &theirs_lines,
            &cluster.theirs,
            cluster.start,
            cluster.end,
            theirs_cursor,
        );

        match (cluster.ours.is_empty(), cluster.theirs.is_empty()) {
            (true, false) => append_lines(&mut output, &theirs_region),
            (false, true) => append_lines(&mut output, &ours_region),
            (false, false) => {
                let base_region = &base_lines[cluster.start..cluster.end];
                if lines_equal(&ours_region, &theirs_region) {
                    append_lines(&mut output, &ours_region);
                } else if lines_equal(&ours_region, base_region) {
                    append_lines(&mut output, &theirs_region);
                } else if lines_equal(&theirs_region, base_region) {
                    append_lines(&mut output, &ours_region);
                } else if options.favor != Favor::Normal {
                    match options.favor {
                        Favor::Normal => unreachable!(),
                        Favor::Ours => append_lines(&mut output, &ours_region),
                        Favor::Theirs => append_lines(&mut output, &theirs_region),
                        Favor::Union => {
                            let (common_start, common_end) =
                                if options.style == ConflictStyle::Diff3 {
                                    (0, 0)
                                } else {
                                    common_edges(&ours_region, &theirs_region)
                                };
                            let ours_middle =
                                &ours_region[common_start..ours_region.len() - common_end];
                            let theirs_middle =
                                &theirs_region[common_start..theirs_region.len() - common_end];
                            append_lines(&mut output, &ours_region[..common_start]);
                            append_lines(&mut output, ours_middle);
                            if (!ours_region[..common_start].is_empty() || !ours_middle.is_empty())
                                && !theirs_middle.is_empty()
                                && !output.ends_with(b"\n")
                            {
                                output.extend_from_slice(marker_eol(&ours_lines, ours_cursor));
                            }
                            append_lines(&mut output, theirs_middle);
                            if common_end > 0 && !output.ends_with(b"\n") {
                                output.extend_from_slice(marker_eol(&ours_lines, ours_cursor));
                            }
                            append_lines(
                                &mut output,
                                &theirs_region[theirs_region.len() - common_end..],
                            );
                        }
                    }
                } else {
                    conflict_count += 1;
                    append_conflict(
                        &mut output,
                        &ours_lines,
                        ours_cursor,
                        &base_lines[cluster.start..cluster.end],
                        &ours_region,
                        &theirs_region,
                        options,
                    );
                }
            }
            (true, true) => unreachable!("every merge cluster contains an edit"),
        }

        base_cursor = cluster.end;
        ours_cursor = ours_end;
        theirs_cursor = theirs_end;
    }
    append_lines(&mut output, &ours_lines[ours_cursor..]);

    Ok(MergeResult {
        content: output,
        conflicts: conflict_count,
    })
}

fn lines(data: &[u8]) -> Vec<Line<'_>> {
    if data.is_empty() {
        return Vec::new();
    }
    let mut result = Vec::new();
    let mut start = 0;
    for (index, &byte) in data.iter().enumerate() {
        if byte == b'\n' {
            result.push(Line {
                bytes: &data[start..index],
                terminated: true,
            });
            start = index + 1;
        }
    }
    if start < data.len() {
        result.push(Line {
            bytes: &data[start..],
            terminated: false,
        });
    }
    result
}

fn append_lines(output: &mut Vec<u8>, lines: &[Line<'_>]) {
    for line in lines {
        output.extend_from_slice(line.bytes);
        if line.terminated {
            output.push(b'\n');
        }
    }
}

fn lines_equal(left: &[Line<'_>], right: &[Line<'_>]) -> bool {
    left.len() == right.len()
        && left
            .iter()
            .zip(right)
            .all(|(left, right)| left.bytes == right.bytes && left.terminated == right.terminated)
}

fn clusters(ours: &[EditRange], theirs: &[EditRange], style: ConflictStyle) -> Vec<Cluster> {
    let mut edits = ours
        .iter()
        .copied()
        .map(|range| TaggedEdit {
            range,
            side: Side::Ours,
        })
        .chain(theirs.iter().copied().map(|range| TaggedEdit {
            range,
            side: Side::Theirs,
        }))
        .collect::<Vec<_>>();
    edits.sort_by_key(|edit| (edit.range.old_start, edit.range.old_end, edit.side));

    let mut result: Vec<Cluster> = Vec::new();
    for edit in edits {
        if let Some(cluster) = result.last_mut()
            && edit.range.old_start <= cluster.end
        {
            cluster.end = cluster.end.max(edit.range.old_end);
            match edit.side {
                Side::Ours => cluster.ours.push(edit.range),
                Side::Theirs => cluster.theirs.push(edit.range),
            }
            continue;
        }
        let mut cluster = Cluster {
            start: edit.range.old_start,
            end: edit.range.old_end,
            ..Cluster::default()
        };
        match edit.side {
            Side::Ours => cluster.ours.push(edit.range),
            Side::Theirs => cluster.theirs.push(edit.range),
        }
        result.push(cluster);
    }

    let mut joined: Vec<Cluster> = Vec::new();
    let mut last_conflict: Option<usize> = None;
    for cluster in result {
        let is_conflict = !cluster.ours.is_empty() && !cluster.theirs.is_empty();
        if style == ConflictStyle::Merge
            && is_conflict
            && let Some(index) = last_conflict
            && cluster.start.saturating_sub(joined[index].end) <= 3
        {
            let mut merged = Cluster {
                start: joined[index].start,
                end: cluster.end,
                ..Cluster::default()
            };
            for component in joined.drain(index..) {
                merged.end = merged.end.max(component.end);
                merged.ours.extend(component.ours);
                merged.theirs.extend(component.theirs);
            }
            merged.ours.extend(cluster.ours);
            merged.theirs.extend(cluster.theirs);
            joined.push(merged);
            last_conflict = Some(joined.len() - 1);
        } else {
            joined.push(cluster);
            last_conflict = is_conflict.then_some(joined.len() - 1);
        }
    }
    joined
}

fn side_region<'a>(
    side: &[Line<'a>],
    edits: &[EditRange],
    start: usize,
    end: usize,
    side_start: usize,
) -> (Vec<Line<'a>>, usize) {
    let mut result = Vec::new();
    let (mut base_cursor, mut side_cursor) = (start, side_start);
    for edit in edits {
        let unchanged = edit.old_start - base_cursor;
        let unchanged_end = side_cursor + unchanged;
        debug_assert_eq!(unchanged_end, edit.new_start);
        result.extend_from_slice(&side[side_cursor..unchanged_end]);
        result.extend_from_slice(&side[edit.new_start..edit.new_end]);
        side_cursor = edit.new_end;
        base_cursor = edit.old_end;
    }
    let unchanged = end - base_cursor;
    result.extend_from_slice(&side[side_cursor..side_cursor + unchanged]);
    side_cursor += unchanged;
    (result, side_cursor)
}

fn append_conflict(
    output: &mut Vec<u8>,
    ours_source: &[Line<'_>],
    ours_start: usize,
    base: &[Line<'_>],
    ours: &[Line<'_>],
    theirs: &[Line<'_>],
    options: &MergeOptions,
) {
    let (common_start, common_end) =
        if matches!(options.style, ConflictStyle::Merge | ConflictStyle::ZDiff3) {
            let edges = common_edges(ours, theirs);
            append_lines(output, &ours[..edges.0]);
            edges
        } else {
            (0, 0)
        };

    let eol = marker_eol(ours_source, ours_start);
    ensure_newline(output, eol);
    let marker_size = if options.marker_size == 0 {
        7
    } else {
        options.marker_size
    };
    append_marker(output, b'<', marker_size, &options.labels[0], eol);
    append_lines(output, &ours[common_start..ours.len() - common_end]);
    ensure_newline(output, eol);
    if matches!(options.style, ConflictStyle::Diff3 | ConflictStyle::ZDiff3) {
        append_marker(output, b'|', marker_size, &options.labels[1], eol);
        append_lines(output, base);
        ensure_newline(output, eol);
    }
    append_marker(output, b'=', marker_size, b"", eol);
    append_lines(output, &theirs[common_start..theirs.len() - common_end]);
    ensure_newline(output, eol);
    append_marker(output, b'>', marker_size, &options.labels[2], eol);

    if common_end > 0 {
        append_lines(output, &theirs[theirs.len() - common_end..]);
    }
}

fn common_edges(ours: &[Line<'_>], theirs: &[Line<'_>]) -> (usize, usize) {
    let limit = ours.len().min(theirs.len());
    let mut common_start = 0;
    let mut common_end = 0;
    while common_start < limit
        && lines_equal(
            &ours[common_start..=common_start],
            &theirs[common_start..=common_start],
        )
    {
        common_start += 1;
    }
    while common_end < limit.saturating_sub(common_start)
        && lines_equal(
            &ours[ours.len() - common_end - 1..ours.len() - common_end],
            &theirs[theirs.len() - common_end - 1..theirs.len() - common_end],
        )
    {
        common_end += 1;
    }
    (common_start, common_end)
}

fn append_marker(output: &mut Vec<u8>, marker: u8, size: usize, label: &[u8], eol: &[u8]) {
    output.extend(std::iter::repeat_n(marker, size));
    if !label.is_empty() {
        output.push(b' ');
        output.extend_from_slice(label);
    }
    output.extend_from_slice(eol);
}

fn ensure_newline(output: &mut Vec<u8>, eol: &[u8]) {
    if !output.is_empty() && !output.ends_with(b"\n") {
        output.extend_from_slice(eol);
    }
}

fn marker_eol(lines: &[Line<'_>], at: usize) -> &'static [u8] {
    for distance in 0..lines.len() {
        let before = at.checked_sub(distance).and_then(|index| lines.get(index));
        let after = lines.get(at.saturating_add(distance));
        for line in [before, after].into_iter().flatten() {
            if line.terminated {
                return if line.bytes.ends_with(b"\r") {
                    b"\r\n"
                } else {
                    b"\n"
                };
            }
        }
    }
    b"\n"
}
