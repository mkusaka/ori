//! Flat row spans. Only v4 needs a name arena; other names live in DIRC.
use super::{
    Entry, Flags, Slot, StatData, Timestamp,
    decode::{bad, take, varint},
};
use fori_core::{Error, HashKind, Id, Result};
use std::ops::Range;

pub(super) mod bounds;
mod name;

#[derive(Clone, Copy)]
pub(super) struct Span {
    pub offset: u32,
    name: u32,
    len: u32,
    bits: u16,
    extra: u16,
}
impl Span {
    #[inline]
    pub(super) fn stage(self) -> u8 {
        ((self.bits >> 12) & 3) as u8
    }
    #[inline]
    pub(super) fn path(self, names: &[u8]) -> Result<&[u8]> {
        name::path(names, self.name as usize, self.len as usize).ok_or_else(bad)
    }
    // The fixed fields stay in the image. Project only when a consumer needs them.
    pub(super) fn entry<'a, H: HashKind>(self, bytes: &[u8], path: &'a [u8], valid: bool) -> Result<Entry<'a, H>> {
        let row = bytes.get(self.offset as usize..).ok_or_else(bad)?;
        let (words, tail) = row.split_at_checked(40).ok_or_else(bad)?;
        let [cs, cn, ms, mn, dev, ino, mode, uid, gid, size] =
            *words.as_chunks::<4>().0.first_chunk::<10>().ok_or_else(bad)?;
        let stat = StatData {
            ctime: Timestamp { sec: u32::from_be_bytes(cs), nsec: u32::from_be_bytes(cn) },
            mtime: Timestamp { sec: u32::from_be_bytes(ms), nsec: u32::from_be_bytes(mn) },
            dev: u32::from_be_bytes(dev),
            ino: u32::from_be_bytes(ino),
            uid: u32::from_be_bytes(uid),
            gid: u32::from_be_bytes(gid),
            size: u32::from_be_bytes(size),
        };
        let flags = Flags {
            assume_valid: self.bits & 0x8000 != 0,
            skip_worktree: self.extra & 0x4000 != 0,
            intent_to_add: self.extra & 0x2000 != 0,
            fsmonitor_valid: valid,
        };
        let id = Id::from_bytes(tail.get(..H::LEN).ok_or_else(bad)?).ok_or_else(bad)?;
        Ok(Entry { path, stat, flags, stage: self.stage(), mode: u32::from_be_bytes(mode), id })
    }
}

struct Directory {
    first: u32,
    end: u32,
    len: u32,
}
#[derive(Default)]
pub(super) struct Layout {
    pub owner: u32,
    pub rows: Vec<Span>,
    pub names: Vec<u8>,
    directories: Vec<Directory>,
    pub racy: Vec<Slot>,
    pub extended: Vec<u32>,
    pub conflicts: Vec<u32>,
    pub has_null: bool,
    pub unnamed: bool,
    pub sparse: bool,
}

fn compressed(data: &mut &[u8], names: &mut Vec<u8>, previous: usize, limit: usize) -> Result<(usize, usize)> {
    let keep = previous.checked_sub(varint(data)?).ok_or_else(bad)?;
    let suffix = take(data, memchr::memchr(0, data).ok_or_else(bad)?)?;
    take(data, 1)?;
    let name = names.len();
    let (prefix, len) = name::expanded(name, previous, keep, suffix.len(), limit).map_err(|error| match error {
        name::Failure::Invalid => bad(),
        name::Failure::Limit => Error::unsupported("expanded index names exceed storage limit"),
    })?;
    names.extend_from_within(prefix);
    names.extend_from_slice(suffix);
    Ok((name, len))
}

#[inline]
fn plain(data: &mut &[u8], expected: usize, header: usize) -> Result<usize> {
    let len = if expected == 4095 { memchr::memchr(0, data).filter(|&n| n >= 4095).ok_or_else(bad)? } else { expected };
    *data = name::next(data, header, len).ok_or_else(bad)?;
    Ok(len)
}

// The active stack contains just the ancestors of the previous path. Its
// entries are created in prefix order, so no sort or path copies are needed.
#[inline]
fn directories(
    dirs: &mut Vec<Directory>,
    active: &mut Vec<usize>,
    prev: &[u8],
    path: &[u8],
    pos: u32,
    count: u32,
) -> Result<()> {
    let mut start = 0;
    while let Some(&i) = active.last() {
        let d = dirs.get_mut(i).ok_or_else(bad)?;
        let n = d.len as usize;
        if path.get(..n) == prev.get(..n) {
            start = n;
            break;
        }
        d.end = pos;
        active.pop();
    }
    let tail = path.get(start..).ok_or_else(bad)?;
    // The common prefix has already been checked for embedded NULs.
    for (i, &b) in tail.iter().enumerate() {
        match b {
            0 => return Err(bad()),
            b'/' => {
                if i == 0 || tail.get(i - 1) == Some(&b'/') {
                    return Err(bad());
                }
                if active.len() >= 128 {
                    return Err(Error::unsupported("index nesting exceeds 128 levels"));
                }
                active.push(dirs.len());
                dirs.push(Directory { first: pos, end: count, len: (start + i + 1) as u32 });
            }
            _ => (),
        }
    }
    Ok(())
}

impl Layout {
    pub(super) fn directory(&self, names: &[u8], dir: &[u8]) -> Range<usize> {
        let dir = dir.strip_suffix(b"/").unwrap_or(dir);
        if dir.is_empty() {
            return 0..self.rows.len();
        }
        let found = self.directories.binary_search_by(|d| {
            let prefix = self
                .rows
                .get(d.first as usize)
                .and_then(|s| s.path(names).ok())
                .and_then(|p| p.get(..d.len as usize))
                .unwrap_or_default();
            bounds::directory(prefix, dir.len(), |head| head.cmp(dir))
        });
        if let Ok(i) = found
            && let Some(d) = self.directories.get(i)
        {
            return d.first as usize..d.end as usize;
        }
        let at = self.rows.partition_point(|s| {
            s.path(names).is_ok_and(|p| bounds::directory(p, dir.len(), |head| head.cmp(dir)).is_lt())
        });
        if self.directories.is_empty() {
            let below = self
                .rows
                .get(at..)
                .unwrap_or_default()
                .partition_point(|s| s.path(names).is_ok_and(|p| bounds::below(p, dir.len(), |head| head == dir)));
            return at..at + below;
        }
        at..at
    }

    pub(super) fn read<H: HashKind, const RANGES: bool, const RACY: bool>(
        data: &mut &[u8],
        bytes: &[u8],
        count: usize,
        version: u32,
        time: Timestamp,
        nanos: bool,
    ) -> Result<Self> {
        let size = bytes.len();
        if size > u32::MAX as usize {
            return Err(Error::unsupported("index exceeds 4 GiB"));
        }
        let fixed = 42 + H::LEN;
        if count > data.len() / fixed {
            return Err(bad());
        }
        let mut layout = Self { owner: super::image::identity()?, rows: Vec::with_capacity(count), ..Self::default() };
        let mut active = Vec::new();
        let limit = size.saturating_mul(8).min(u32::MAX as usize);
        let mut previous: Option<Span> = None;
        let mut prefix = 0;
        let mut depth = 0;
        for i in 0..count as u32 {
            let offset = size - data.len();
            // Keep one bounds check for the fixed header, including the
            // few stat fields needed to collect racy slots.
            let Some((fields, rest)) = data.split_at_checked(fixed) else { return Err(bad()) };
            *data = rest;
            let Some([_, _, sec, nsec, _, _, mode]) = fields.as_chunks::<4>().0.first_chunk::<7>() else {
                return Err(bad());
            };
            let mtime = Timestamp { sec: u32::from_be_bytes(*sec), nsec: u32::from_be_bytes(*nsec) };
            let mode = u32::from_be_bytes(*mode);
            layout.has_null |= fields.get(40..40 + H::LEN).ok_or_else(bad)?.iter().all(|&b| b == 0);
            let Some(flags) = fields.last_chunk() else { return Err(bad()) };
            let bits = u16::from_be_bytes(*flags);
            let extra = if bits & 0x4000 != 0 {
                let extra = u16::from_be_bytes(take(data, 2)?.try_into().map_err(|_| bad())?);
                if extra & !0x6000 != 0 {
                    return Err(Error::unsupported("index entry flags"));
                }
                layout.extended.push(i);
                extra
            } else {
                0
            };
            let expected = usize::from(bits & 4095);
            let (name, len, names) = if version == 4 {
                let (name, len) = compressed(data, &mut layout.names, previous.map_or(0, |p| p.len as usize), limit)?;
                if len.min(4095) != expected {
                    return Err(bad());
                }
                (name, len, layout.names.as_slice())
            } else {
                let name = size - data.len();
                let len = plain(data, expected, name - offset)?;
                (name, len, bytes)
            };
            let row = Span { offset: offset as u32, name: name as u32, len: len as u32, bits, extra };
            let path = row.path(names)?;
            let prev = match previous {
                Some(p) => p.path(names)?,
                None => b"",
            };
            // The shared directory prefix is already ordered and validated.
            // Compare only the remaining names for siblings in a sequential scan.
            if !RANGES && prefix != 0 && path.get(..prefix) != prev.get(..prefix) {
                prefix = 0;
                depth = 0;
            }
            let tail = path.get(prefix..).ok_or_else(bad)?;
            if path.is_empty() {
                if !prev.is_empty() {
                    return Err(bad());
                }
                layout.unnamed = true;
            } else if match prev.get(prefix..).ok_or_else(bad)?.cmp(tail) {
                std::cmp::Ordering::Less => false,
                std::cmp::Ordering::Equal => previous.is_some_and(|p| p.stage() == 0 || p.stage() >= row.stage()),
                std::cmp::Ordering::Greater => true,
            } {
                return Err(Error::corrupt("unordered index entries"));
            }
            if RANGES {
                directories(&mut layout.directories, &mut active, prev, path, i, count as u32)?;
            } else {
                let base = prefix;
                for n in memchr::memchr2_iter(0, b'/', tail) {
                    if tail.get(n) == Some(&0) || n + base == prefix {
                        return Err(bad());
                    }
                    depth += 1;
                    if depth > 128 {
                        return Err(Error::unsupported("index nesting exceeds 128 levels"));
                    }
                    prefix = base + n + 1;
                }
            }
            if row.stage() != 0 {
                layout.conflicts.push(i);
            }
            if layout.sparse && prev.ends_with(b"/") && path.starts_with(prev) {
                return Err(bad());
            }
            if mode == 0o040000 {
                if extra & 0x4000 == 0 || row.stage() != 0 || !path.ends_with(b"/") {
                    return Err(bad());
                }
                layout.sparse = true;
            } else if path.ends_with(b"/") {
                return Err(bad());
            }
            if RACY && (StatData { mtime, ..StatData::default() }).is_racy(mode, time, nanos) {
                layout.racy.push(Slot(layout.owner, i));
            }
            layout.rows.push(row);
            previous = Some(row);
        }
        Ok(layout)
    }
}

#[test]
fn aligned_names_still_require_eight_zero_bytes() -> Result<()> {
    // The 62-byte SHA-1 header and two-byte name end on a row boundary.
    let row = b"ab\0\0\0\0\0\0\0\0next";
    let mut data = row.as_slice();
    assert_eq!(plain(&mut data, 2, 62)?, 2);
    assert_eq!(data, b"next");
    for i in 2..10 {
        let mut short = &row[..i];
        assert!(plain(&mut short, 2, 62).is_err());
        assert_eq!(short, &row[..i]);
        let mut corrupt = *row;
        corrupt[i] = 1;
        let mut data = corrupt.as_slice();
        assert!(plain(&mut data, 2, 62).is_err());
        assert_eq!(data, corrupt);
    }
    Ok(())
}

#[test]
fn compressed_name_uses_only_the_last_prefix_and_fits_exactly() -> Result<()> {
    let mut names = b"olderdir/a".to_vec();
    let mut data = b"\x01b\0next".as_slice();
    assert!(compressed(&mut data, &mut names, 5, 14).is_err());
    assert_eq!(names, b"olderdir/a");
    let mut data = b"\x01b\0next".as_slice();
    let (start, len) = compressed(&mut data, &mut names, 5, 15)?;
    assert_eq!(name::path(&names, start, len), Some(b"dir/b".as_slice()));
    assert_eq!(names, b"olderdir/adir/b");
    assert_eq!(data, b"next");
    assert_eq!(name::path(&names, start, usize::MAX), None);
    Ok(())
}
