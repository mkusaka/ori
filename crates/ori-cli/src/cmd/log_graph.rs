//! Lane layout for `log --graph`.
//!
//! Every lane carries the commit it is waiting for. Laying out a commit
//! produces the rows Git draws for it: octopus expansion rows, the commit
//! row, the post-merge row, and collapsing rows that walk edges left one
//! half column at a time until each sits on its lane.

use ori_core::ObjectId;

const DEFAULT_PALETTE: [&str; 12] = [
    "\x1b[31m",
    "\x1b[32m",
    "\x1b[33m",
    "\x1b[34m",
    "\x1b[35m",
    "\x1b[36m",
    "\x1b[1;31m",
    "\x1b[1;32m",
    "\x1b[1;33m",
    "\x1b[1;34m",
    "\x1b[1;35m",
    "\x1b[1;36m",
];

#[derive(Clone, Copy)]
struct Lane {
    oid: ObjectId,
    color: usize,
}

/// How the previous commit's last row left its lanes, for the cosmetic
/// continuation Git draws on the next commit row.
enum LastRow {
    Other,
    /// Lanes entered from the left with `\` in a post-merge row.
    PostMerge(Vec<bool>),
    /// Lanes entered from the right with `/` in a collapsing row.
    Collapse(Vec<bool>),
}

struct Edge {
    pos: usize,
    target: usize,
    color: usize,
}

/// Hands out the half positions edges start collapsing from: each lane and
/// parent edge takes the next free column, except that once a merge has
/// added columns, the first edge bound for the same lane as the previous one
/// joins it in place.
#[derive(Default)]
struct Slots {
    edges: Vec<Edge>,
    next: usize,
    join: bool,
    last: Option<usize>,
}

impl Slots {
    fn take(&mut self, target: usize, color: usize) {
        if self.join && self.last == Some(target) {
            self.join = false;
            self.edges.push(Edge {
                pos: self.next - 2,
                target,
                color,
            });
            return;
        }
        self.edges.push(Edge {
            pos: self.next,
            target,
            color,
        });
        self.next += 2;
        self.last = Some(target);
    }
}

#[derive(Clone)]
pub(super) struct Row(Vec<(u8, Option<usize>)>);

impl Row {
    fn new(width: usize) -> Self {
        Self(vec![(b' ', None); width])
    }

    fn put(&mut self, pos: usize, ch: u8, color: Option<usize>) {
        if pos >= self.0.len() {
            self.0.resize(pos + 1, (b' ', None));
        }
        self.0[pos] = (ch, color);
    }

    pub(super) fn width(&self) -> usize {
        self.0.len()
    }

    pub(super) fn render(&self, palette: &[&str], out: &mut Vec<u8>) {
        for &(ch, color) in &self.0 {
            match color.filter(|_| ch != b' ' && !palette.is_empty()) {
                Some(color) => {
                    out.extend_from_slice(palette[color % palette.len()].as_bytes());
                    out.push(ch);
                    out.extend_from_slice(b"\x1b[m");
                }
                None => out.push(ch),
            }
        }
    }
}

pub(super) struct Rows {
    pub(super) before: Vec<Row>,
    pub(super) commit: Row,
    pub(super) after: Vec<Row>,
    /// The lanes as they stand before the commit row.
    pub(super) padding_before: Row,
    /// The lanes as they stand once the commit's rows are done.
    pub(super) padding_after: Row,
}

pub(super) struct Graph {
    lanes: Vec<Lane>,
    color: Option<usize>,
    palette_len: usize,
    last: LastRow,
    padded: bool,
    /// The column of the previous commit when its rows ended on a post-merge
    /// row; octopus expansion rows continue the diagonals right of it.
    post_merge_at: Option<usize>,
}

pub(super) fn palette(configured: Option<&[String]>) -> Vec<&'static str> {
    match configured {
        Some(names) => names
            .iter()
            .map(|name| super::history_commands::color_sequence(name).unwrap_or(""))
            .collect(),
        None => DEFAULT_PALETTE.to_vec(),
    }
}

fn insert(lanes: &mut Vec<Lane>, oid: ObjectId, color: usize) -> usize {
    lanes
        .iter()
        .position(|lane| lane.oid == oid)
        .unwrap_or_else(|| {
            lanes.push(Lane { oid, color });
            lanes.len() - 1
        })
}

impl Graph {
    pub(super) fn new(palette_len: usize) -> Self {
        Self {
            lanes: Vec::new(),
            color: None,
            palette_len: palette_len.max(1),
            last: LastRow::Other,
            padded: false,
            post_merge_at: None,
        }
    }

    /// Records that message lines continued past the commit's rows on
    /// padding rows, which ends the continuation the next commit row would
    /// otherwise draw (octopus expansion rows still continue).
    pub(super) fn padded(&mut self) {
        self.padded = true;
    }

    fn next_color(&mut self) -> usize {
        let next = self.color.map_or(0, |color| (color + 1) % self.palette_len);
        self.color = Some(next);
        next
    }

    pub(super) fn add(&mut self, oid: ObjectId, parents: &[ObjectId], marker: u8) -> Rows {
        let old = std::mem::take(&mut self.lanes);
        let ci = old
            .iter()
            .position(|lane| lane.oid == oid)
            .unwrap_or(old.len());
        let in_columns = ci < old.len();
        let merge = parents.len() > 1;

        let mut new = Vec::<Lane>::new();
        let mut lane_target = vec![0; old.len()];
        let mut parent_target = Vec::with_capacity(parents.len());
        for i in 0..=old.len() {
            if i == ci {
                for parent in parents {
                    let fresh = if merge || !in_columns {
                        self.next_color()
                    } else {
                        self.color.unwrap_or(0)
                    };
                    let color = old
                        .iter()
                        .find(|lane| lane.oid == *parent)
                        .map_or(fresh, |lane| lane.color);
                    parent_target.push(insert(&mut new, *parent, color));
                }
            } else if i < old.len() {
                lane_target[i] = insert(&mut new, old[i].oid, old[i].color);
            }
        }

        let skew = merge && parent_target[0] < ci;
        let shift = if merge {
            parents.len() - 1 - usize::from(skew)
        } else {
            0
        };
        let right = if in_columns { old.len() - ci - 1 } else { 0 };
        let expansion = if shift >= 2 && right > 0 {
            2 * (shift - 1)
        } else {
            0
        };

        let mut slots = Slots::default();
        for i in 0..=old.len() {
            if i == ci {
                if parents.is_empty() {
                    slots.next += 2;
                    slots.last = None;
                }
                for (k, &target) in parent_target.iter().enumerate() {
                    let color = new[target].color;
                    if k == 0 && skew {
                        let pos = if ci - target > 1 {
                            2 * target + 3
                        } else {
                            2 * target
                        };
                        slots.edges.push(Edge { pos, target, color });
                    } else {
                        slots.take(target, color);
                    }
                    if k == 0 && merge {
                        slots.join = shift > 0;
                    }
                }
            } else if i < old.len() {
                slots.take(lane_target[i], old[i].color);
            }
        }
        // A merge whose last edge joined a neighbour added no column, so its
        // diagonals do not carry on into the next commit row.
        let widened = shift > 0 && slots.join;
        let lane_pos = |i: usize| slots.edges[if i < ci { i } else { parents.len() + i - 1 }].pos;
        let width = slots.next.max(2 * (old.len() + usize::from(!in_columns)));
        let lane_color = |lane: &Lane| Some(lane.color);
        let moves_right = |i: usize| i > ci && lane_pos(i) > 2 * i + expansion;

        let mut padding_before = Row::new(width);
        for (i, lane) in old.iter().enumerate() {
            padding_before.put(2 * i, b'|', lane_color(lane));
        }

        let mut before = Vec::new();
        for offset in 0..expansion {
            let mut row = Row::new(width);
            for (i, lane) in old.iter().enumerate() {
                let continues = offset > 0 || self.post_merge_at.is_some_and(|at| i > at);
                if i <= ci || !continues {
                    row.put(2 * i, b'|', lane_color(lane));
                } else {
                    row.put(2 * i + offset, b'\\', lane_color(lane));
                }
            }
            before.push(row);
        }

        let mut commit = Row::new(width);
        let mut last = std::mem::replace(&mut self.last, LastRow::Other);
        if std::mem::take(&mut self.padded) {
            last = LastRow::Other;
        }
        for (i, lane) in old.iter().enumerate() {
            if i == ci {
                continue;
            }
            if i < ci {
                commit.put(2 * i, b'|', lane_color(lane));
                continue;
            }
            let ch = if moves_right(i)
                && (expansion > 0 || matches!(&last, LastRow::PostMerge(entered) if entered[i]))
            {
                b'\\'
            } else if !moves_right(i)
                && lane_target[i] < i
                && matches!(&last, LastRow::Collapse(entered) if entered[i])
            {
                b'/'
            } else {
                b'|'
            };
            commit.put(2 * i + expansion, ch, lane_color(lane));
        }
        commit.put(2 * ci, marker, None);
        if shift >= 2 {
            let dot = 2 * ci + 2 * shift - 2;
            for x in 2 * ci + 1..=dot {
                let slot = (x - 2 * ci + 3) / 2;
                let color = new[parent_target[slot + usize::from(skew)]].color;
                commit.put(x, if x == dot { b'.' } else { b'-' }, Some(color));
            }
        }

        let mut after = Vec::new();
        let mut entered_right = vec![false; new.len()];
        if merge {
            let mut row = Row::new(width);
            for (i, lane) in old.iter().enumerate().take(ci) {
                row.put(2 * i, b'|', lane_color(lane));
            }
            for (k, &target) in parent_target.iter().enumerate() {
                let color = Some(new[target].color);
                if k == 0 && skew {
                    row.put(2 * ci - 1, b'/', color);
                    for x in (2 * target + 3..2 * ci - 1).step_by(2) {
                        row.put(x, b'_', color);
                    }
                    continue;
                }
                let slot = k - usize::from(skew);
                if slot == 0 {
                    row.put(2 * ci, b'|', color);
                } else {
                    row.put(2 * (ci + slot) - 1, b'\\', color);
                    entered_right[target] |= target == ci + slot;
                }
            }
            for i in ci + 1..old.len() {
                let from = 2 * i + expansion;
                if moves_right(i) {
                    row.put(from + 1, b'\\', lane_color(&old[i]));
                    entered_right[lane_target[i]] |= lane_pos(i) == 2 * lane_target[i];
                } else {
                    row.put(from, b'|', lane_color(&old[i]));
                }
            }
            after.push(row);
        }
        let mut edges = slots.edges;

        let mut entered_slash = None;
        loop {
            edges.sort_by_key(|edge| (edge.pos, edge.target));
            edges.dedup_by(|a, b| a.pos == b.pos && a.target == b.target);
            if edges.iter().all(|edge| edge.pos == 2 * edge.target) {
                break;
            }
            let mut row = Row::new(width);
            let mut occupied = vec![None; width + 2];
            let mut entered = vec![false; new.len()];
            let mut moved = false;
            let mut next = Vec::with_capacity(edges.len());
            for edge in edges {
                if edge.pos == 2 * edge.target {
                    row.put(edge.pos, b'|', Some(edge.color));
                    occupied[edge.pos] = Some(edge.target);
                    next.push(edge);
                    continue;
                }
                let step = match occupied[edge.pos - 1] {
                    None => edge.pos - 1,
                    Some(target) if target == edge.target => continue,
                    Some(_) => edge.pos - 2,
                };
                let pos = slide_left(
                    &mut row,
                    &mut occupied,
                    (edge.pos, step),
                    edge.target,
                    edge.color,
                    !moved,
                );
                moved = true;
                if pos == 2 * edge.target {
                    entered[edge.target] = true;
                }
                next.push(Edge { pos, ..edge });
            }
            edges = next;
            after.push(row);
            entered_slash = Some(entered);
        }
        self.post_merge_at = (merge && entered_slash.is_none()).then_some(ci);
        self.last = match entered_slash {
            Some(entered) => LastRow::Collapse(entered),
            None if widened => LastRow::PostMerge(entered_right),
            None => LastRow::Other,
        };

        let mut padding_after = Row::new(width);
        for (j, lane) in new.iter().enumerate() {
            padding_after.put(2 * j, b'|', lane_color(lane));
        }
        self.lanes = new;
        Rows {
            before,
            commit,
            after,
            padding_before,
            padding_after,
        }
    }
}

/// Draws an edge that steps from half position `from` to `slash`. The
/// first edge to move in a row may then run horizontally (`_`) towards its
/// lane, stopping one column short. Returns where the edge rests after this
/// row; an edge drawn just right of its lane has arrived.
fn slide_left(
    row: &mut Row,
    occupied: &mut [Option<usize>],
    (from, slash): (usize, usize),
    target: usize,
    color: usize,
    horizontal: bool,
) -> usize {
    row.put(slash, b'/', Some(color));
    occupied[slash] = Some(target);
    let mut pos = slash;
    if horizontal {
        for x in (2 * target + 3..from.saturating_sub(2)).step_by(2) {
            row.put(x, b'_', Some(color));
            occupied[x] = Some(target);
            pos = pos.min(x);
        }
    }
    if pos == 2 * target + 1 {
        2 * target
    } else {
        pos
    }
}
