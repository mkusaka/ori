//! Three-way content merge. Inputs to the low-level driver are already
//! normalized; attribute and filter decisions belong to its caller.
use super::{Edit, Options, Side, Whitespace, Workspace, is_binary};
use std::ops::Range;

mod region;

#[derive(Default, Clone, Copy, PartialEq, Eq, Debug)]
pub enum Style {
    #[default]
    Merge,
    Diff3,
    ZDiff3,
}
#[derive(Default, Clone, Copy, PartialEq, Eq, Debug)]
pub enum Favor {
    #[default]
    Conflict,
    Ours,
    Theirs,
    Union,
}
#[derive(Default, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub enum Level {
    Minimal,
    Eager,
    Zealous,
    #[default]
    ZealousAlnum,
}
#[derive(Default, Clone, Copy, Debug)]
pub enum Driver {
    #[default]
    Auto,
    Binary,
    VirtualAncestor,
}
#[derive(Clone, Copy, Debug)]
pub struct Settings<'a> {
    pub diff: Options<'a>,
    pub style: Style,
    pub favor: Favor,
    pub level: Level,
    pub driver: Driver,
    pub marker_size: u16,
    pub ours: &'a [u8],
    pub base: &'a [u8],
    pub theirs: &'a [u8],
}
impl Settings<'_> {
    /// The ordinary low-level text driver is less aggressive than merge-file
    /// about combining conflicts separated by punctuation-only lines.
    pub fn low_level() -> Self {
        Self { level: Level::Zealous, ..Self::default() }
    }
}
impl Default for Settings<'_> {
    fn default() -> Self {
        Self {
            diff: Options { indent_heuristic: false, ..Options::default() },
            style: Style::Merge,
            favor: Favor::Conflict,
            level: Level::ZealousAlnum,
            driver: Driver::Auto,
            marker_size: 7,
            ours: b"",
            base: b"",
            theirs: b"",
        }
    }
}
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Outcome {
    pub data: Vec<u8>,
    pub conflicts: usize,
    pub binary: bool,
}
#[derive(Default)]
pub struct Merger {
    left: Workspace,
    right: Workspace,
    refine: Workspace,
    blocks: Vec<Block>,
    refined: Vec<Block>,
}
#[derive(Clone, Copy)]
struct Image<'a> {
    side: &'a Side,
    data: &'a [u8],
}
impl<'a> Image<'a> {
    fn bytes(self, r: &Range<usize>) -> &'a [u8] {
        self.side
            .offsets
            .get(r.start)
            .zip(self.side.offsets.get(r.end))
            .and_then(|(&i, &j)| self.data.get(i..j))
            .unwrap_or_default()
    }
    fn line(self, i: usize) -> &'a [u8] {
        self.side.line(self.data, i)
    }
    fn crlf(self, pos: usize) -> Option<bool> {
        let mut line = self.line(pos);
        if !line.ends_with(b"\n") {
            line = self.line(pos.checked_sub(1)?);
        }
        line.ends_with(b"\n").then(|| line.ends_with(b"\r\n"))
    }
}
struct Images<'a> {
    base: Image<'a>,
    left: Image<'a>,
    right: Image<'a>,
}
struct Block {
    base: Range<usize>,
    a: Range<usize>,
    b: Range<usize>,
    take: Favor,
}

// A connected component of touching base intervals is one tentative
// replacement. Project its unchanged gaps through each side independently.
fn combine(mut left: &[Edit], mut right: &[Edit], images: &Images<'_>, settings: Settings<'_>, out: &mut Vec<Block>) {
    let (mut prev, mut i, mut j) = (0, 0, 0);
    out.clear();
    while let Some(start) = left.first().into_iter().chain(right.first()).map(|e| e.old.start).min() {
        let mut end = start;
        let (mut x, mut y) = (0, 0);
        loop {
            if let Some(e) = left.get(x)
                && region::extend(&mut end, &e.old)
            {
                x += 1;
            } else if let Some(e) = right.get(y)
                && region::extend(&mut end, &e.old)
            {
                y += 1;
            } else {
                break;
            }
        }
        let base = start..end;
        let anchor = |e: &Edit| (e.old.end, e.new.end);
        let a = region::project(prev, i, &base, left[..x].last().map(anchor));
        let b = region::project(prev, j, &base, right[..y].last().map(anchor));
        (prev, i, j) = (end, a.end, b.end);
        let take = match (x, y) {
            (0, _) => Favor::Theirs,
            (_, 0) => Favor::Ours,
            (1, 1)
                if settings.level != Level::Minimal
                    && left.first().map(|e| &e.old) == right.first().map(|e| &e.old)
                    && a.len() == b.len()
                    && a.clone().zip(b.clone()).all(|(i, j)| {
                        settings.diff.whitespace.equivalent(images.left.line(i), images.right.line(j))
                    }) =>
            {
                // Identical replacements are context, not barriers to
                // combining the conflicts on their two sides.
                left = &left[x..];
                right = &right[y..];
                continue;
            }
            _ => Favor::Conflict,
        };
        out.push(Block { base, a, b, take });
        left = &left[x..];
        right = &right[y..];
    }
}
impl Block {
    fn trim(&mut self, images: &Images<'_>, mode: Whitespace) {
        let same = |i, j| mode.equivalent(images.left.line(i), images.right.line(j));
        while !self.a.is_empty() && !self.b.is_empty() && same(self.a.start, self.b.start) {
            self.a.start += 1;
            self.b.start += 1;
        }
        while !self.a.is_empty() && !self.b.is_empty() && same(self.a.end - 1, self.b.end - 1) {
            self.a.end -= 1;
            self.b.end -= 1;
        }
    }
}

// Git xmerge.c combines nearby conflicts, including longer intervening
// punctuation-only runs at the merge-file level.
fn push(out: &mut Vec<Block>, block: Block, images: &Images<'_>, level: Level) {
    if let Some(prev) = out.last_mut()
        && prev.take == Favor::Conflict
        && block.take == Favor::Conflict
    {
        let gap = prev.a.end..block.a.start;
        if gap.len() <= 3
            || level == Level::ZealousAlnum && !images.left.bytes(&gap).iter().any(u8::is_ascii_alphanumeric)
        {
            prev.a.end = block.a.end;
            prev.b.end = block.b.end;
            return;
        }
    }
    out.push(block);
}
fn refine(
    blocks: &mut Vec<Block>,
    workspace: &mut Workspace,
    images: &Images<'_>,
    settings: Settings<'_>,
    out: &mut Vec<Block>,
) {
    out.clear();
    for mut block in blocks.drain(..) {
        if block.take != Favor::Conflict || settings.style != Style::Merge || settings.level < Level::Zealous {
            if block.take == Favor::Conflict && settings.style == Style::ZDiff3 {
                block.trim(images, settings.diff.whitespace);
            }
            out.push(block);
            continue;
        }
        if block.a.is_empty() || block.b.is_empty() {
            push(out, block, images, settings.level);
            continue;
        }
        let parts = workspace.diff(images.left.bytes(&block.a), images.right.bytes(&block.b), settings.diff);
        if parts.is_empty() {
            block.take = Favor::Ours;
            out.push(block);
            continue;
        }
        for edit in parts {
            let a = region::absolute(&block.a, &edit.old);
            let b = region::absolute(&block.b, &edit.new);
            push(out, Block { a, b, base: 0..0, take: Favor::Conflict }, images, settings.level);
        }
    }
}
fn marker(out: &mut Vec<u8>, byte: u8, width: u16, label: &[u8], eol: &[u8]) {
    out.extend(std::iter::repeat_n(byte, if width == 0 { 7 } else { width.into() }));
    if !label.is_empty() {
        out.push(b' ');
        out.extend_from_slice(label);
    }
    out.extend_from_slice(eol);
}
fn terminated(out: &mut Vec<u8>, data: &[u8], eol: &[u8]) {
    out.extend_from_slice(data);
    if !data.is_empty() && !data.ends_with(b"\n") {
        out.extend_from_slice(eol);
    }
}
fn render(blocks: &[Block], images: &Images<'_>, s: Settings<'_>) -> Outcome {
    let mut result = Outcome::default();
    let out = &mut result.data;
    let mut cursor = 0;
    for block in blocks {
        out.extend_from_slice(images.left.bytes(&(cursor..block.a.start)));
        cursor = block.a.end;
        let a = images.left.bytes(&block.a);
        let b = images.right.bytes(&block.b);
        let cr = images.left.crlf(block.a.start.saturating_sub(1)) != Some(false)
            && images.right.crlf(block.b.start.saturating_sub(1)) != Some(false)
            && images.base.crlf(0) == Some(true);
        let eol: &[u8] = if cr { b"\r\n" } else { b"\n" };
        match if block.take == Favor::Conflict { s.favor } else { block.take } {
            Favor::Ours => out.extend_from_slice(a),
            Favor::Theirs => out.extend_from_slice(b),
            Favor::Union => {
                terminated(out, a, eol);
                out.extend_from_slice(b);
            }
            Favor::Conflict => {
                result.conflicts += 1;
                marker(out, b'<', s.marker_size, s.ours, eol);
                terminated(out, a, eol);
                if s.style != Style::Merge {
                    marker(out, b'|', s.marker_size, s.base, eol);
                    terminated(out, images.base.bytes(&block.base), eol);
                }
                marker(out, b'=', s.marker_size, b"", eol);
                terminated(out, b, eol);
                marker(out, b'>', s.marker_size, s.theirs, eol);
            }
        }
    }
    out.extend_from_slice(images.left.bytes(&(cursor..images.left.side.ids.len())));
    result
}
fn binary(bytes: &[u8]) -> bool {
    bytes.len() > super::MAX_TEXT_SIZE || is_binary(bytes)
}

impl Merger {
    /// Unlike the low-level merge driver, merge-file rejects binary inputs
    /// instead of choosing a tentative working tree version.
    pub fn merge_file(
        &mut self,
        base: &[u8],
        ours: &[u8],
        theirs: &[u8],
        settings: Settings<'_>,
    ) -> fori_core::Result<Outcome> {
        if matches!(settings.driver, Driver::Binary) || [ours, base, theirs].into_iter().any(binary) {
            return Err(fori_core::Error::invalid("cannot merge binary files"));
        }
        Ok(self.text(base, ours, theirs, settings))
    }
    /// Low-level merge, including the built-in binary driver.
    pub fn merge(&mut self, base: &[u8], ours: &[u8], theirs: &[u8], settings: Settings<'_>) -> Outcome {
        if matches!(settings.driver, Driver::Binary) || [base, ours, theirs].into_iter().any(binary) {
            let (data, conflicts) = match (settings.driver, settings.favor) {
                (Driver::VirtualAncestor, _) => (base, 0),
                (_, Favor::Theirs) => (theirs, 0),
                (_, Favor::Ours) => (ours, 0),
                _ => (ours, 1),
            };
            return Outcome { data: data.to_vec(), conflicts, binary: true };
        }
        self.text(base, ours, theirs, settings)
    }
    fn text(&mut self, base: &[u8], ours: &[u8], theirs: &[u8], settings: Settings<'_>) -> Outcome {
        if self.left.diff(base, ours, settings.diff).is_empty() {
            return Outcome { data: theirs.to_vec(), ..Outcome::default() };
        }
        if self.right.diff(base, theirs, settings.diff).is_empty() {
            return Outcome { data: ours.to_vec(), ..Outcome::default() };
        }
        let images = Images {
            base: Image { side: &self.left.old, data: base },
            left: Image { side: &self.left.new, data: ours },
            right: Image { side: &self.right.new, data: theirs },
        };
        combine(&self.left.edits, &self.right.edits, &images, settings, &mut self.blocks);
        refine(&mut self.blocks, &mut self.refine, &images, settings, &mut self.refined);
        render(&self.refined, &images, settings)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn touching_edits_bridge_a_conflict_after_an_insertion() {
        let settings = Settings { style: Style::Diff3, ours: b"O", base: b"B", theirs: b"T", ..Settings::default() };
        let result = Merger::default().merge(
            b"start\nanchor\na\nb\nc\nd\nmid\ne\nend\n",
            b"start\nextra\nanchor\nA\nb\nC\nd\nmid\ne\nend\n",
            b"start\nanchor\na\nB\nc\nd\nmid\nE\nend\n",
            settings,
        );
        assert_eq!(result.conflicts, 1);
        assert_eq!(
            result.data,
            b"start\nextra\nanchor\n<<<<<<< O\nA\nb\nC\n||||||| B\na\nb\nc\n=======\na\nB\nc\n>>>>>>> T\nd\nmid\nE\nend\n"
        );
    }

    #[test]
    fn refinement_levels() {
        let mut m = Merger::default();
        let run = |m: &mut Merger, level, ours: &[u8], theirs: &[u8]| {
            m.merge(b"base\n", ours, theirs, Settings { level, ..Settings::default() }).conflicts
        };
        assert_eq!(run(&mut m, Level::Minimal, b"a\n", b"a\n"), 1);
        assert_eq!(run(&mut m, Level::Eager, b"a\n", b"a\n"), 0);
        let (a, b) = (b"a\n{\n}\n{\n}\nb\n", b"x\n{\n}\n{\n}\ny\n");
        assert_eq!(run(&mut m, Level::Eager, a, b), 1);
        assert_eq!(run(&mut m, Level::Zealous, a, b), 2);
        assert_eq!(run(&mut m, Level::ZealousAlnum, a, b), 1);
    }

    #[test]
    fn unlabeled_incomplete_lines_and_union() {
        let mut m = Merger::default();
        let settings = Settings { marker_size: 0, ..Settings::low_level() };
        assert_eq!(m.merge(b"", b"a", b"b", settings).data, b"<<<<<<<\na\n=======\nb\n>>>>>>>\n");
        assert_eq!(m.merge(b"", b"a", b"b", Settings { favor: Favor::Union, ..settings }).data, b"a\nb");
    }
}
