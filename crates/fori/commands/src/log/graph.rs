//! A lane names the next commit awaited by an edge. Each step replaces one
//! lane with its parents, then routes duplicate edges back to their lane.
use fori_core::{Error, HashKind, Id, Result};

#[derive(Default)]
pub(crate) struct Settings {
    pub enabled: bool,
    pub no_indent: bool,
    pub limit: usize,
    pub prefix: Vec<u8>,
    pub linear: Option<Vec<u8>>,
    pub boundary: bool,
    pub oldest: Option<usize>,
}

struct Lane<H: HashKind> {
    id: Id<H>,
    merged: bool,
    color: usize,
}

pub(crate) struct Graph<H: HashKind> {
    lanes: Vec<Lane<H>>,
    depth: usize,
    cascade: bool,
    peek: Option<(Id<H>, bool)>,
    colors: Vec<Vec<u8>>,
    color: usize,
    limit: usize,
    prior: usize,
    // Whether a visible post-merge row added edges, if it is the latest row.
    spreading: Option<bool>,
    last: Vec<Option<usize>>,
    separate: bool,
    skipped: bool,
    header: Option<usize>,
}

#[derive(Default)]
struct Row {
    bytes: Vec<u8>,
    width: usize,
}
impl Row {
    fn push(&mut self, c: u8) {
        self.bytes.push(c);
        self.width += 1;
    }
    fn spaces(&mut self, n: usize) {
        self.bytes.extend(std::iter::repeat_n(b' ', n));
        self.width += n;
    }
    fn truncate(&mut self) {
        self.push(b'~');
        self.push(b' ');
    }
    fn finish(mut self, width: usize) -> Vec<u8> {
        self.spaces(width.saturating_sub(self.width));
        self.bytes
    }
}

impl<H: HashKind> Graph<H> {
    pub(crate) fn new(settings: &Settings, paint: bool, config: Option<&[u8]>) -> Self {
        let mut colors = Vec::new();
        if paint {
            let palette = config.unwrap_or(
                b"red,green,yellow,blue,magenta,cyan,bold red,bold green,bold yellow,bold blue,bold magenta,bold cyan",
            );
            for word in palette.split(|&c| c == b',').map(<[u8]>::trim_ascii).filter(|w| !w.is_empty()) {
                if let Ok(code) = crate::colour::parse(word) {
                    colors.push(code);
                }
            }
        }
        Self {
            lanes: Vec::new(),
            depth: 0,
            cascade: false,
            peek: None,
            color: colors.len().saturating_sub(1),
            colors,
            limit: if settings.limit == 0 { usize::MAX } else { settings.limit },
            prior: 0,
            spreading: None,
            last: Vec::new(),
            separate: false,
            skipped: false,
            header: None,
        }
    }
    fn edge(&self, row: &mut Row, color: usize, c: u8) {
        if let Some(code) = self.colors.get(color) {
            row.bytes.extend_from_slice(code);
            row.push(c);
            row.bytes.extend_from_slice(b"\x1b[m");
        } else {
            row.push(c);
        }
    }
    pub(super) fn indent(&self, id: Id<H>, parents: usize) -> usize {
        let count = self.lanes.len() + usize::from(!self.lanes.iter().any(|lane| lane.id == id));
        count.saturating_add(parents.saturating_sub(1)).min(self.limit).saturating_mul(2)
    }
    pub(crate) fn peek(&mut self, next: Id<H>, another_root: bool) {
        self.peek = Some((next, another_root));
    }
    pub(super) fn separator(&mut self) {
        self.separate = true;
    }

    pub(super) fn end_header(&mut self, len: usize) {
        self.header = Some(len);
    }

    pub(super) fn skip(&mut self, id: Id<H>, parents: &[Id<H>]) -> Result<()> {
        // Hidden non-merges advance the same lanes without building a routing table.
        let at = self.lanes.iter().position(|lane| lane.id == id);
        match parents {
            [] => {
                if let Some(i) = at {
                    self.lanes.remove(i);
                }
            }
            [parent] => {
                let target = self.lanes.iter().position(|lane| lane.id == *parent);
                if at.is_none() {
                    self.color = (self.color + 1) % self.colors.len().max(1);
                }
                match (at, target) {
                    (Some(i), Some(j)) if i == j => self.lanes[i].merged = false,
                    (Some(i), Some(j)) if i < j => self.lanes[i] = self.lanes.remove(j),
                    (Some(i), Some(_)) => {
                        self.lanes.remove(i);
                    }
                    (Some(i), None) => self.lanes[i] = Lane { id: *parent, merged: false, color: self.color },
                    (None, None) => self.lanes.push(Lane { id: *parent, merged: false, color: self.color }),
                    (None, Some(_)) => (),
                }
            }
            _ => return self.draw(id, parents, b'*', b"", None, &mut Vec::new()),
        }
        self.skipped = true;
        Ok(())
    }

    pub(crate) fn draw(
        &mut self,
        id: Id<H>,
        parents: &[Id<H>],
        mark: u8,
        prefix: &[u8],
        body: Option<&[u8]>,
        out: &mut Vec<u8>,
    ) -> Result<()> {
        // A continuing single lane needs neither a routing table nor a new
        // lane vector. Keep the general renderer for roots and transitions.
        if let [parent] = parents
            && let [lane] = self.lanes.as_mut_slice()
            && lane.id == id
            && !self.separate
            && !self.skipped
            && let Some(body) = body
            && !body.is_empty()
            && self.header.is_none_or(|len| len == body.len())
        {
            lane.id = *parent;
            lane.color = self.color;
            lane.merged = false;
            self.header = None;
            self.depth = 0;
            self.cascade = false;
            self.peek = None;
            self.prior = 0;
            self.last.clear();
            self.spreading = None;
            for (i, line) in body.split_inclusive(|&c| c == b'\n').enumerate() {
                out.extend_from_slice(prefix);
                if i == 0 {
                    out.extend_from_slice(&[mark, b' ']);
                } else if let Some(code) = self.colors.get(self.color) {
                    out.extend_from_slice(code);
                    out.extend_from_slice(b"|\x1b[m ");
                } else {
                    out.extend_from_slice(b"| ");
                }
                out.extend_from_slice(line);
            }
            return Ok(());
        }
        let at = self.lanes.iter().position(|l| l.id == id).unwrap_or(self.lanes.len());
        let size = self.lanes.len().max(at + 1);
        let merge = parents.len() > 1;
        let mut next: Vec<Lane<H>> = Vec::new();
        let mut route = Vec::new();
        let mut width = 0usize;
        let mut left = false;
        let mut added = 0usize;
        let mut joined = false;
        let mut destinations = Vec::new();
        for i in 0..size {
            let ids = if i == at {
                parents
            } else if let Some(lane) = self.lanes.get(i) {
                std::slice::from_ref(&lane.id)
            } else {
                continue;
            };
            if ids.is_empty() {
                width += 2;
            }
            for (j, &target) in ids.iter().enumerate() {
                if i == at && (merge || at == self.lanes.len()) {
                    self.color = (self.color + 1) % self.colors.len().max(1);
                }
                let color = self.lanes.iter().find(|l| l.id == target).map_or(self.color, |l| l.color);
                // graph.c keeps the mark when a second path reaches the same commit.
                let merged = if i == at { j > 0 } else { self.lanes.get(i).is_some_and(|l| l.merged) };
                let dest = next.iter().position(|l| l.id == target).unwrap_or_else(|| {
                    next.push(Lane { id: target, color, merged: false });
                    next.len() - 1
                });
                if let Some(lane) = next.get_mut(dest) {
                    lane.merged |= merged;
                }
                if i == at {
                    destinations.push(dest);
                }
                let mut pos = width;
                if merge && i == at && j == 0 {
                    left = dest < i;
                    added = parents.len() - 1 - usize::from(left);
                    if left {
                        pos = width.saturating_sub(((i - dest) * 2).saturating_sub(3).max(1));
                    } else {
                        width += 2;
                    }
                } else if i != at && added > 0 && width >= 2 && route.get(width - 2) == Some(&Some(dest)) {
                    pos = width - 2;
                    added = 0;
                    joined = true;
                } else {
                    width += 2;
                }
                if route.len() <= pos {
                    route.resize(pos + 1, None);
                }
                if let Some(slot) = route.get_mut(pos) {
                    *slot = Some(dest);
                }
            }
        }
        let Some(body) = body else {
            // The revision advanced the lanes without showing its graph rows.
            self.lanes = next;
            self.skipped = true;
            return Ok(());
        };
        width = width.min(self.limit.saturating_mul(2).saturating_add(2));
        let dashes = parents.len().saturating_sub(2 + usize::from(left));
        // A root above an unrelated tip must not imply a vertical edge.
        // Consecutive roots cascade across four columns before wrapping.
        let mut indent = 0;
        let mut connector = None;
        if let Some((following, another_root)) = self.peek.take()
            && parents.is_empty()
            && at + 1 == size
            && !self.lanes.get(at).is_some_and(|l| l.merged)
            && (self.depth > 0 || !next.iter().any(|l| l.id == following))
        {
            if self.depth == 0 && another_root {
                self.cascade = true;
            }
            if !another_root && self.depth.is_multiple_of(4) {
                self.cascade = false;
            }
            self.depth += 1;
            indent = ((self.depth - usize::from(self.cascade)) % 4) * 2;
            if at < self.lanes.len() && !self.cascade {
                let mut row = Row::default();
                for (i, lane) in self.lanes.iter().enumerate() {
                    if i == at {
                        row.push(b' ');
                        self.edge(&mut row, lane.color, b'\\');
                    } else {
                        self.edge(&mut row, lane.color, b'|');
                    }
                    row.push(b' ');
                }
                connector = Some(row.finish(width));
            }
        } else {
            self.depth = 0;
            self.cascade = false;
        }
        // graph.c: lines pending before the commit take the separator's place.
        if std::mem::take(&mut self.separate) && !self.skipped && (at + 1 >= size || dashes == 0) && connector.is_none()
        {
            self.last.clear();
            self.spreading = None;
            let mut row = Row::default();
            for (i, lane) in self.lanes.iter().enumerate() {
                if i >= self.limit {
                    row.truncate();
                    break;
                }
                self.edge(&mut row, lane.color, b'|');
                row.spaces(if i == at && parents.len() > 2 { (parents.len() - 2) * 2 } else { 1 });
            }
            out.extend_from_slice(prefix);
            out.extend(row.finish(width));
            out.push(b'\n');
        }
        if std::mem::take(&mut self.skipped) {
            out.extend_from_slice(prefix);
            out.extend_from_slice(b"...");
            out.extend(std::iter::repeat_n(b' ', width.saturating_sub(3)));
            out.push(b'\n');
        }
        if at + 1 < size {
            for n in 0..dashes * 2 {
                let mut row = Row::default();
                for (i, lane) in self.lanes.iter().enumerate() {
                    if i > at && i >= self.limit {
                        row.truncate();
                        break;
                    }
                    let slant = i > at && (n > 0 || self.spreading.is_some() && i > self.prior);
                    self.edge(&mut row, lane.color, if slant { b'\\' } else { b'|' });
                    row.spaces(1 + if i == at { n } else { 0 });
                }
                out.extend_from_slice(prefix);
                out.extend(row.finish(width));
                out.push(b'\n');
            }
        }
        if let Some(connector) = connector {
            out.extend_from_slice(prefix);
            out.extend(connector);
            out.push(b'\n');
        }
        width += indent;
        let mut row = Row::default();
        for i in 0..size {
            if i == at {
                row.spaces(indent);
                row.push(mark);
                if i >= self.limit {
                    row.push(b' ');
                    break;
                }
                for j in 0..dashes {
                    if let Some(lane) = destinations.get(j + 2 + usize::from(left)).and_then(|&k| next.get(k)) {
                        self.edge(&mut row, lane.color, b'-');
                        if i + j + 1 >= self.limit {
                            row.truncate();
                            break;
                        }
                        self.edge(&mut row, lane.color, if j + 1 == dashes { b'.' } else { b'-' });
                    }
                }
            } else if i >= self.limit {
                row.truncate();
                break;
            } else if let Some(lane) = self.lanes.get(i) {
                let c = if i > at && added > 0 {
                    if added > 1 || self.spreading == Some(true) && i > self.prior { b'\\' } else { b'|' }
                } else if self.last.get(i * 2 + 1) == Some(&Some(i))
                    && route.get(i * 2).copied().flatten().is_none_or(|n| n < i)
                {
                    b'/'
                } else {
                    b'|'
                };
                self.edge(&mut row, lane.color, c);
            }
            row.push(b' ');
        }
        let (heading, patch) = body.split_at(self.header.take().unwrap_or(body.len()).min(body.len()));
        let mut lines = heading.split_inclusive(|&c| c == b'\n');
        let mut newline = false;
        let mut emit = |row: Vec<u8>| {
            if newline {
                out.push(b'\n');
            }
            out.extend_from_slice(prefix);
            out.extend(row);
            let text = lines.next().unwrap_or(b"\n");
            out.extend_from_slice(text);
            newline = !text.ends_with(b"\n");
        };
        emit(row.finish(width));
        self.prior = at;
        self.last.clear();
        let post_merge = merge && (at < self.limit || destinations.first().is_some_and(|&n| n < self.limit));
        self.spreading = post_merge.then_some(added > 0);
        if post_merge {
            let mut row = Row::default();
            let mut bridge = None;
            'outer: for i in 0..size {
                if i == at {
                    for (j, &dest) in destinations.iter().enumerate() {
                        let Some(lane) = next.get(dest) else { continue };
                        let c = match j + usize::from(!left) {
                            0 => b'/',
                            1 => b'|',
                            _ => b'\\',
                        };
                        self.edge(&mut row, lane.color, c);
                        if i + j / 2 >= self.limit && i + j / 2 <= self.lanes.len() {
                            row.spaces(j % 2);
                            row.truncate();
                            break 'outer;
                        }
                        if c == b'\\' {
                            if i + j.div_ceil(2) >= self.limit && j + 1 < parents.len() {
                                row.truncate();
                                break 'outer;
                            }
                            if added > 0 || j + 1 < parents.len() {
                                row.push(b' ');
                            }
                        }
                    }
                    if added == 0 && !joined {
                        row.push(b' ');
                    }
                } else if i >= self.limit {
                    row.truncate();
                    break;
                } else if let Some(lane) = self.lanes.get(i) {
                    self.edge(&mut row, lane.color, if i > at && added > 0 { b'\\' } else { b'|' });
                    if i > at {
                        if i + 1 < self.limit {
                            row.push(b' ');
                        }
                    } else if !left || i + 1 != at {
                        if let Some(color) = bridge {
                            self.edge(&mut row, color, b'_');
                        } else {
                            row.push(b' ');
                        }
                    }
                    if parents.first() == Some(&lane.id) {
                        bridge = Some(lane.color);
                    }
                }
            }
            emit(row.finish(width));
        }
        self.lanes = next;
        let mut budget = route.len();
        while route.iter().enumerate().any(|(pos, &d)| d.is_some_and(|n| n != pos / 2)) {
            if budget == 0 {
                return Err(Error::invalid("invalid graph routing"));
            }
            budget -= 1;
            let jump = self.collapse(&mut route)?;
            self.last.clone_from(&route);
            self.spreading = None;
            let mut row = Row::default();
            let mut horizontal = false;
            for (pos, slot) in route.iter_mut().enumerate() {
                if pos == self.limit.saturating_mul(2) {
                    row.truncate();
                }
                let visible = pos / 2 < self.limit;
                let Some(dest) = *slot else {
                    if visible {
                        row.push(b' ');
                    }
                    continue;
                };
                let c = if pos == 2 * dest {
                    b'|'
                } else if jump.is_some_and(|(to, end)| to == dest && pos != end) {
                    horizontal = true;
                    if pos != dest * 2 + 3 {
                        *slot = None;
                    }
                    b'_'
                } else {
                    if horizontal && jump.is_some_and(|(_, end)| pos <= end) {
                        *slot = None;
                    }
                    b'/'
                };
                if visible && let Some(lane) = self.lanes.get(dest) {
                    self.edge(&mut row, lane.color, c);
                }
            }
            emit(row.finish(width));
        }
        let mut pad = Row::default();
        for (i, lane) in self.lanes.iter().enumerate() {
            if i >= self.limit {
                pad.truncate();
                break;
            }
            self.edge(&mut pad, lane.color, b'|');
            pad.push(b' ');
        }
        let padding = pad.finish(width);
        for line in lines.chain(patch.split_inclusive(|&c| c == b'\n')) {
            out.extend_from_slice(prefix);
            out.extend_from_slice(&padding);
            out.extend_from_slice(line);
        }
        Ok(())
    }

    // Advance all edges one cell left. Only one edge per row can span
    // several columns horizontally without obscuring another crossing.
    fn collapse(&self, route: &mut Vec<Option<usize>>) -> Result<Option<(usize, usize)>> {
        let mut cells = vec![None; route.len()];
        let mut jump = None;
        for (i, &slot) in route.iter().enumerate() {
            let Some(dest) = slot else { continue };
            let mut pos = i;
            if dest * 2 < i {
                pos -= 1;
                if let Some(other) = cells.get(pos).copied().flatten() {
                    if other == dest {
                        continue;
                    }
                    pos = pos.checked_sub(1).ok_or_else(|| Error::invalid("invalid graph edge"))?;
                }
                if jump.is_none() {
                    jump = Some((dest, pos));
                    for n in (dest * 2 + 3..i.saturating_sub(2)).step_by(2) {
                        if let Some(cell) = cells.get_mut(n) {
                            *cell = Some(dest);
                        }
                    }
                }
            }
            if let Some(cell) = cells.get_mut(pos) {
                *cell = Some(dest);
            }
        }
        if cells.last() == Some(&None) {
            cells.pop();
        }
        *route = cells;
        Ok(jump)
    }
}

#[test]
fn octopus_expansion_continues_preceding_post_merge_lanes() -> Result<()> {
    use fori_core::Sha1;
    let oid = |n| Id::<Sha1>::from_bytes(&[n; 20]).expect("SHA-1 width");
    let mut graph = Graph::new(&Settings::default(), false, None);
    graph.lanes = (1..=3).map(|n| Lane { id: oid(n), merged: false, color: 0 }).collect();
    let mut out = Vec::new();
    graph.draw(oid(1), &[oid(4), oid(2)], b'*', b"", Some(b"one\n"), &mut out)?;
    out.clear();
    graph.draw(oid(2), &[oid(5), oid(6), oid(7)], b'*', b"", Some(b"two\n"), &mut out)?;
    assert!(out.starts_with(b"| | \\"), "{}", String::from_utf8_lossy(&out));
    Ok(())
}

#[test]
fn first_line_of_a_two_parent_merge_keeps_unshifted_lanes_vertical() -> Result<()> {
    use fori_core::Sha1;
    let oid = |n| Id::<Sha1>::from_bytes(&[n; 20]).expect("SHA-1 width");
    let mut graph = Graph::new(&Settings::default(), false, None);
    graph.lanes = (1..=3).map(|n| Lane { id: oid(n), merged: false, color: 0 }).collect();
    let mut out = Vec::new();
    graph.draw(oid(1), &[oid(4), oid(2)], b'*', b"", Some(b"one\n"), &mut out)?;
    out.clear();
    graph.draw(oid(2), &[oid(5), oid(6)], b'*', b"", Some(b"two\n"), &mut out)?;
    assert!(out.starts_with(b"| * |"), "{}", String::from_utf8_lossy(&out));
    Ok(())
}

#[test]
fn hidden_lanes_match_full_routing() -> Result<()> {
    use fori_core::Sha1;
    let oid = |n| Id::<Sha1>::from_bytes(&[n; 20]).expect("SHA-1 width");
    let graph = || {
        let mut graph = Graph::new(&Settings::default(), true, None);
        graph.lanes = (1..=3).map(|n| Lane { id: oid(n), merged: n != 1, color: n as usize }).collect();
        graph
    };
    let lanes = |g: &Graph<Sha1>| g.lanes.iter().map(|l| (l.id, l.color, l.merged)).collect::<Vec<_>>();
    for id in 1..=4 {
        for parent in 0..=4 {
            let parents: Vec<_> = (parent != 0).then(|| oid(parent)).into_iter().collect();
            let (mut fast, mut full) = (graph(), graph());
            fast.skip(oid(id), &parents)?;
            full.draw(oid(id), &parents, b'*', b"", None, &mut Vec::new())?;
            assert_eq!(lanes(&fast), lanes(&full));
            assert_eq!(fast.color, full.color);
        }
    }
    Ok(())
}
