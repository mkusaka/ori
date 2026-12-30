use crate::output_error;
use fori_core::{Error, Result};
use fori_diff::text::{Stat, is_binary, rename::Signature};
use std::{io::Write, ops::Range};

#[derive(Clone, Copy)]
enum Measure {
    Changes,
    Lines,
    Files,
}

#[derive(Clone, Copy)]
pub(super) struct Settings {
    measure: Measure,
    cumulative: bool,
    threshold: usize,
}
impl Default for Settings {
    fn default() -> Self {
        Self { measure: Measure::Changes, cumulative: false, threshold: 30 }
    }
}

fn threshold(value: &[u8]) -> Option<usize> {
    let mut parts = value.split(|&b| b == b'.');
    let whole = std::str::from_utf8(parts.next()?).ok()?.parse::<usize>().ok()?;
    let fraction = parts.next().unwrap_or_default();
    if parts.next().is_some() || !fraction.iter().all(u8::is_ascii_digit) {
        return None;
    }
    let tenth = fraction.first().map_or(0, |d| usize::from(d.saturating_sub(b'0')));
    whole.checked_mul(10)?.checked_add(tenth)
}

impl Settings {
    pub(super) fn by_line(self) -> bool {
        matches!(self.measure, Measure::Lines)
    }

    pub(super) fn option(&mut self, arg: &[u8]) -> Result<bool> {
        let params = match arg {
            b"--dirstat" => b"".as_slice(),
            b"--cumulative" => b"cumulative".as_slice(),
            b"--dirstat-by-file" => b"files".as_slice(),
            _ if let Some(value) = arg.strip_prefix(b"--dirstat-by-file=") => {
                self.measure = Measure::Files;
                value
            }
            _ => {
                let Some(value) = arg.strip_prefix(b"--dirstat=").or_else(|| arg.strip_prefix(b"-X")) else {
                    return Ok(false);
                };
                value
            }
        };
        if let Some(details) = self.parse(params) {
            return Err(Error::invalid(format!("Failed to parse --dirstat/-X option parameter: {details}")));
        }
        Ok(true)
    }

    pub(super) fn parse(&mut self, value: &[u8]) -> Option<String> {
        let mut errors = Vec::new();
        for part in value.split(|&b| b == b',') {
            match part {
                b"" => (),
                b"changes" => self.measure = Measure::Changes,
                b"files" => self.measure = Measure::Files,
                b"lines" => self.measure = Measure::Lines,
                b"cumulative" => self.cumulative = true,
                b"noncumulative" => self.cumulative = false,
                _ => {
                    if let Some(n) = threshold(part) {
                        self.threshold = n;
                    } else {
                        errors.push(String::from_utf8_lossy(part));
                    }
                }
            }
        }
        (!errors.is_empty()).then(|| errors.join(", "))
    }

    fn damage(self, stat: Stat, old: &[u8], new: &[u8], filesystem: bool) -> usize {
        // Filesystem pairs have no validated object IDs, even after rename scoring.
        if old == new {
            return usize::from(filesystem && !matches!(self.measure, Measure::Lines));
        }
        match self.measure {
            Measure::Files => 1,
            Measure::Lines => match stat {
                Stat::Text { added, deleted } => added.saturating_add(deleted),
                Stat::Binary { old, new } => old.saturating_add(new).div_ceil(64),
            },
            Measure::Changes if old.is_empty() || new.is_empty() => old.len().max(new.len()),
            Measure::Changes => {
                let before = Signature::new(old, is_binary(old));
                let after = Signature::new(new, is_binary(new));
                let (copied, added) = before.copied_and_added(&after);
                old.len().saturating_sub(copied).saturating_add(added).max(1)
            }
        }
    }
}

#[derive(Default)]
pub(super) struct Directories {
    paths: Vec<u8>,
    rows: Vec<(Range<usize>, usize)>,
    total: usize,
}
#[derive(Default)]
struct Directory<'a> {
    name: &'a [u8],
    weight: usize,
    children: usize,
    direct: bool,
}

impl Directories {
    pub(super) fn record(
        &mut self,
        settings: Settings,
        path: &[u8],
        stat: Stat,
        old: &[u8],
        new: &[u8],
        filesystem: bool,
    ) {
        self.add(path, settings.damage(stat, old, new, filesystem));
    }

    pub(super) fn tree(&mut self, settings: Settings, path: &[u8]) {
        // A changed tree has no line counts, but contributes the minimum
        // damage of one in both file and change mode.
        if !settings.by_line() {
            self.add(path, 1);
        }
    }

    fn add(&mut self, path: &[u8], weight: usize) {
        let start = self.paths.len();
        self.paths.extend_from_slice(path);
        self.total = self.total.saturating_add(weight);
        self.rows.push((start..self.paths.len(), weight));
    }

    pub(super) fn render(&mut self, settings: Settings, out: &mut Vec<u8>) -> Result<()> {
        if self.total == 0 {
            return Ok(());
        }
        let path = |span: &Range<usize>| self.paths.get(span.clone()).unwrap_or_default();
        self.rows.sort_unstable_by(|a, b| path(&a.0).cmp(path(&b.0)));
        // Close directories in postorder. A single subdirectory with no
        // direct files would just repeat its child's percentage.
        let mut stack = Vec::<Directory<'_>>::new();
        for (name, weight) in self.rows.iter().map(|(s, w)| (path(s), *w)).chain([(b"".as_slice(), 0)]) {
            while stack.last().is_some_and(|dir| !name.starts_with(dir.name)) {
                let Some(dir) = stack.pop() else { break };
                let mut carry = dir.weight;
                let share = (dir.weight as u128 * 1000) / self.total as u128;
                if dir.weight != 0 && (dir.direct || dir.children > 1) && share >= settings.threshold as u128 {
                    write!(out, "{:4}.{}% ", share / 10, share % 10).map_err(output_error)?;
                    out.extend_from_slice(dir.name);
                    out.push(b'\n');
                    if !settings.cumulative {
                        carry = 0;
                    }
                }
                if let Some(parent) = stack.last_mut() {
                    parent.weight = parent.weight.saturating_add(carry);
                }
            }
            let prefix = stack.last().map_or(0, |dir| dir.name.len());
            for (i, _) in name.iter().enumerate().skip(prefix).filter(|(_, b)| **b == b'/') {
                if let Some(parent) = stack.last_mut() {
                    parent.children = parent.children.saturating_add(1);
                }
                if let Some(name) = name.get(..=i) {
                    stack.push(Directory { name, ..Default::default() });
                }
            }
            if let Some(dir) = stack.last_mut() {
                dir.direct = true;
                dir.weight = dir.weight.saturating_add(weight);
            }
        }
        Ok(())
    }
}
