//! Reusable interning without storing borrowed keys in the workspace.
use super::Side;
use std::{
    collections::HashMap,
    hash::{BuildHasherDefault, Hasher},
    ops::Range,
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
    pub fn equivalent(self, a: &[u8], b: &[u8]) -> bool {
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
        // Equal lines are compared byte by byte; this only has to spread them.
        let mix = |state: u64, word: u64| {
            let wide = u128::from(state ^ word) * u128::from(0x9e37_79b9_7f4a_7c15_u64);
            (wide as u64) ^ (wide >> 64) as u64
        };
        let mut state = mix(0x2545_f491_4f6c_dd1d, s.len() as u64);
        match self {
            Self::IgnoreAll | Self::IgnoreChange => {
                state = self.normalized(s).fold(1, |state, c| mix(state.rotate_left(5), u64::from(c)));
            }
            _ => {
                let (words, rest) = s.as_chunks::<8>();
                for word in words {
                    state = mix(state.rotate_left(5), u64::from_ne_bytes(*word));
                }
                let mut last = [0; 8];
                last[..rest.len()].copy_from_slice(rest);
                state = mix(state.rotate_left(5), u64::from_ne_bytes(last));
            }
        }
        state
    }
    fn same(self, x: &[u8], y: &[u8]) -> bool {
        x == y || matches!(self, Self::IgnoreAll | Self::IgnoreChange) && self.normalized(x).eq(self.normalized(y))
    }
    pub(super) fn blank(self, s: &[u8]) -> bool {
        if self == Self::Exact { s.len() <= 1 } else { s.iter().copied().all(space) }
    }
}

/// The key is the hash of a line already.
#[derive(Default)]
struct Hashed(u64);
impl Hasher for Hashed {
    fn write(&mut self, bytes: &[u8]) {
        self.0 = bytes.iter().fold(self.0, |state, &c| state.rotate_left(8) ^ u64::from(c));
    }
    fn write_u64(&mut self, key: u64) {
        self.0 = key;
    }
    fn finish(&self) -> u64 {
        self.0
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
    heads: HashMap<u64, usize, BuildHasherDefault<Hashed>>,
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
        for side in [&mut *a, &mut *b] {
            side.ids.clear();
            side.offsets.clear();
            side.offsets.push(0);
        }
        self.intern(a, old, new, false, 0..old.len(), mode);
        // Equal bytes are of the same class under every mode. Take the lines
        // shared at both ends from the first side instead of hashing them again.
        let (head, tail) = shared(old, new);
        let first = a.offsets.partition_point(|&offset| offset <= head) - 1;
        b.ids.extend_from_slice(&a.ids[..first]);
        b.offsets.extend_from_slice(&a.offsets[1..=first]);
        self.intern(b, old, new, true, head..new.len() - tail, mode);
        let last = a.offsets.partition_point(|&offset| offset < old.len() - tail);
        b.ids.extend_from_slice(&a.ids[last..]);
        b.offsets.extend(a.offsets[last + 1..].iter().map(|offset| new.len() - (old.len() - offset)));
        for side in [a, b] {
            side.changed.clear();
            side.changed.resize(side.ids.len(), false);
        }
        self.entries.len()
    }
    fn intern(&mut self, side: &mut Side, old: &[u8], new: &[u8], second: bool, range: Range<usize>, mode: Whitespace) {
        let mut start = range.start;
        let data = if second { new } else { old };
        for line in split_lines(&data[range]) {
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
    }
}

/// `data.split_inclusive(|&c| c == b'\n')`, without a call for every byte.
fn split_lines(data: &[u8]) -> impl Iterator<Item = &[u8]> {
    let last = data.last().is_some_and(|&c| c != b'\n').then_some(data.len());
    let mut from = 0;
    memchr::memchr_iter(b'\n', data).map(|i| i + 1).chain(last).map(move |end| {
        let line = &data[from..end];
        from = end;
        line
    })
}

/// Lengths of the whole lines that both texts have at their start and end.
fn shared(old: &[u8], new: &[u8]) -> (usize, usize) {
    const CHUNK: usize = 4096;
    let blocks = old.chunks(CHUNK).zip(new.chunks(CHUNK)).take_while(|(a, b)| a == b).map(|(a, _)| a.len());
    let mut head = blocks.sum::<usize>();
    head += old[head..].iter().zip(&new[head..]).take_while(|(a, b)| a == b).count();
    head = memchr::memrchr(b'\n', &old[..head]).map_or(0, |i| i + 1);
    let (old, new) = (&old[head..], &new[head..]);
    let blocks = old.rchunks(CHUNK).zip(new.rchunks(CHUNK)).take_while(|(a, b)| a == b).map(|(a, _)| a.len());
    let mut tail = blocks.sum::<usize>();
    let rest = old[..old.len() - tail].iter().rev().zip(new[..new.len() - tail].iter().rev());
    tail += rest.take_while(|(a, b)| a == b).count();
    let end = &old[old.len() - tail..];
    (head, memchr::memchr(b'\n', end).map_or(0, |i| end.len() - i - 1))
}

#[test]
fn shared_ends_keep_every_class() {
    // Compare with interning all of the second side.
    let texts =
        ["", "a", "a\n", "a\nb\n", "b\na\n", "a\nb", "a\na\nb\na\n", "a\nc\nb\na\n", "b\n\na", "\n", "\n\n", "a \nb\n"];
    let long = |s: &str| format!("{}{s}{}", "x\ny\n".repeat(3000), "z\n".repeat(5000));
    let texts: Vec<_> = texts.iter().map(|s| s.to_string()).chain(texts.iter().map(|s| long(s))).collect();
    for mode in [Whitespace::Exact, Whitespace::IgnoreAll, Whitespace::IgnoreSpaceAtEol] {
        for (old, new) in texts.iter().flat_map(|a| texts.iter().map(move |b| (a.as_bytes(), b.as_bytes()))) {
            let (mut table, mut a, mut b) = (Table::default(), Side::default(), Side::default());
            let classes = table.load(&mut a, &mut b, old, new, mode);
            let (mut plain, mut c, mut d) = (Table::default(), Side::default(), Side::default());
            c.offsets.push(0);
            d.offsets.push(0);
            plain.intern(&mut c, old, new, false, 0..old.len(), mode);
            plain.intern(&mut d, old, new, true, 0..new.len(), mode);
            assert_eq!(classes, plain.entries.len());
            assert_eq!((&a.ids, &a.offsets, &b.ids, &b.offsets), (&c.ids, &c.offsets, &d.ids, &d.offsets));
        }
    }
}
