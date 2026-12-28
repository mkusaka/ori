//! Reusable interning without storing borrowed keys in the workspace.
use super::Side;
use std::{
    collections::{HashMap, hash_map::DefaultHasher},
    hash::Hasher,
};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Whitespace {
    #[default]
    Exact,
    IgnoreCrAtEol,
    IgnoreSpaceAtEol,
    IgnoreChange,
    IgnoreAll,
}

pub(super) fn space(c: u8) -> bool {
    matches!(c, b' ' | b'\t' | b'\r' | b'\n')
}
impl Whitespace {
    pub(super) fn equivalent(self, a: &[u8], b: &[u8]) -> bool {
        self.same(self.trim(a), self.trim(b))
    }
    fn trim(self, mut s: &[u8]) -> &[u8] {
        match self {
            Self::Exact => s,
            Self::IgnoreCrAtEol => s.strip_suffix(b"\r\n").or_else(|| s.strip_suffix(b"\n")).unwrap_or(s),
            _ => {
                while let Some((&c, rest)) = s.split_last()
                    && space(c)
                {
                    s = rest;
                }
                s
            }
        }
    }
    fn normalized(self, s: &[u8]) -> impl Iterator<Item = u8> {
        let mut previous = false;
        s.iter().copied().filter_map(move |c| {
            if !space(c) {
                previous = false;
                Some(c)
            } else if self == Self::IgnoreChange && !previous {
                previous = true;
                Some(b' ')
            } else {
                None
            }
        })
    }
    fn hash(self, s: &[u8]) -> u64 {
        let mut state = DefaultHasher::new();
        match self {
            Self::IgnoreAll | Self::IgnoreChange => {
                for c in self.normalized(s) {
                    state.write_u8(c);
                }
            }
            _ => state.write(s),
        }
        state.finish()
    }
    fn same(self, x: &[u8], y: &[u8]) -> bool {
        x == y || matches!(self, Self::IgnoreAll | Self::IgnoreChange) && self.normalized(x).eq(self.normalized(y))
    }
    pub(super) fn blank(self, s: &[u8]) -> bool {
        if self == Self::Exact { s.len() <= 1 } else { s.iter().copied().all(space) }
    }
}

struct Class {
    second: bool,
    start: usize,
    end: usize,
    next: Option<usize>,
}
#[derive(Default)]
pub(super) struct Table {
    heads: HashMap<u64, usize>,
    entries: Vec<Class>,
}
impl Table {
    #[cfg(test)]
    pub(super) fn storage(&self) -> ((usize, usize), usize) {
        (super::buffer(&self.entries), self.heads.capacity())
    }
    pub(super) fn load(&mut self, a: &mut Side, b: &mut Side, old: &[u8], new: &[u8], mode: Whitespace) -> usize {
        self.heads.clear();
        self.entries.clear();
        for (side, data, second) in [(a, old, false), (b, new, true)] {
            side.ids.clear();
            side.offsets.clear();
            side.offsets.push(0);
            let mut start = 0;
            for line in data.split_inclusive(|&c| c == b'\n') {
                let key = mode.trim(line);
                let hash = mode.hash(key);
                let head = self.heads.get(&hash).copied();
                let mut cursor = head;
                let id = loop {
                    let Some(index) = cursor else {
                        let id = self.entries.len();
                        self.entries.push(Class { second, start, end: start + key.len(), next: head });
                        self.heads.insert(hash, id);
                        break id;
                    };
                    let entry = &self.entries[index];
                    let bytes = if entry.second { new } else { old };
                    if bytes.get(entry.start..entry.end).is_some_and(|other| mode.same(key, other)) {
                        break index;
                    }
                    cursor = entry.next;
                };
                side.ids.push(id);
                start += line.len();
                side.offsets.push(start);
            }
            side.changed.clear();
            side.changed.resize(side.ids.len(), false);
        }
        self.entries.len()
    }
}
