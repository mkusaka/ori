//! Flat row spans. Only v4 needs a name arena; other names live in DIRC.
use super::{Entry, Slot, StatData, Timestamp, decode::bad, fixed, flags, plain, stat_words, varint};
use fori_core::{Error, HashKind, Id, Result};
use std::ops::Range;

mod arena;
pub(super) mod bounds;
mod components;
mod compressed;
mod header;
mod lookup;
mod name;
mod prefix;
mod ranges;
mod scan;
mod stack;
mod storage;
mod uncompressed;
mod validate;
use stack::Directory;
pub(super) use storage::Span;

fn component_error(failure: validate::Failure) -> Error {
    match failure {
        validate::Failure::Invalid => bad(),
        validate::Failure::Depth => Error::unsupported("index nesting exceeds 128 levels"),
    }
}

impl Span {
    #[inline]
    pub(super) fn stage(self) -> u8 {
        validate::stage(self.bits)
    }
    #[inline]
    pub(super) fn path(self, names: &[u8]) -> Result<&[u8]> {
        storage::path(self, names).ok_or_else(bad)
    }
    pub(super) fn fixed_len<H: HashKind>(self) -> usize {
        42 + H::LEN + 2 * usize::from(flags::extended(self.bits))
    }
    // The fixed fields stay in the image. Project only when a consumer needs them.
    #[inline(always)]
    pub(super) fn entry<'a, H: HashKind>(self, bytes: &[u8], path: &'a [u8], valid: bool) -> Result<Entry<'a, H>> {
        let fields = storage::fields(self, bytes, H::LEN).ok_or_else(bad)?;
        let (stat, mode) = stat_words::read(fields.stat, u32::from_be_bytes).ok_or_else(bad)?;
        let flags = flags::decode(self.bits, self.extra, valid);
        let id = Id::from_bytes(fields.id).ok_or_else(bad)?;
        Ok(Entry { path, stat, flags, stage: self.stage(), mode, id })
    }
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

fn compressed(
    data: &mut &[u8],
    names: &mut Vec<u8>,
    previous: usize,
    limit: usize,
    expected: usize,
) -> Result<(usize, usize)> {
    arena::expand(data, names, previous, limit, expected, |s| memchr::memchr(0, s), Vec::extend_from_within).map_err(
        |error| match error {
            name::Failure::Invalid => bad(),
            name::Failure::Limit => Error::unsupported("expanded index names exceed storage limit"),
        },
    )
}

#[inline]
fn plain(data: &mut &[u8], expected: usize, header: usize) -> Result<usize> {
    let input = *data;
    uncompressed::read(data, expected, header, || memchr::memchr(0, input)).ok_or_else(bad)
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
    let start = stack::close(dirs, active, pos, |n| path.get(..n) == prev.get(..n)).ok_or_else(bad)?;
    let tail = path.get(start..).ok_or_else(bad)?;
    // A sibling without a separator has neither a new range nor a
    // component error. Leave all separator and depth checks to the scanner.
    if memchr::memchr2(0, b'/', tail).is_none() {
        return Ok(());
    }
    ranges::scan(dirs, active, tail, start, pos, count).map_err(component_error)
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
        lookup::range(
            &self.directories,
            found,
            || {
                self.rows.partition_point(|s| {
                    s.path(names).is_ok_and(|p| bounds::directory(p, dir.len(), |head| head.cmp(dir)).is_lt())
                })
            },
            |at| {
                self.rows.get(at..).map_or(0, |tail| {
                    tail.partition_point(|s| {
                        s.path(names).is_ok_and(|p| bounds::below(p, dir.len(), |head| head == dir))
                    })
                })
            },
        )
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
        let limit = storage::budget(size).ok_or_else(|| Error::unsupported("index exceeds 4 GiB"))?;
        let total = scan::admit(data.len(), H::LEN, count).ok_or_else(bad)?;
        let mut rows = super::buffers::take_rows();
        rows.reserve_exact(count);
        let mut layout = Self { owner: super::image::identity()?, rows, ..Self::default() };
        let mut active = Vec::new();
        let mut prefix = 0;
        let mut depth = 0;
        scan::collect(total, &mut layout.rows, data, |i, previous, data| {
            let offset = size - data.len();
            let header::Header { stat, mode, id, bits, extra } = header::read(data, H::LEN, u32::from_be_bytes)
                .map_err(|e| match e {
                    fixed::Failure::Truncated => bad(),
                    fixed::Failure::Unsupported => Error::unsupported("index entry flags"),
                })?;
            layout.has_null |= id.iter().all(|&b| b == 0);
            if flags::extended(bits) {
                layout.extended.push(i);
            }
            let expected = flags::expected(bits);
            let (name, len, names) = if version == 4 {
                let prior = previous.map_or(0, |p| p.len as usize);
                let (name, len) = compressed(data, &mut layout.names, prior, limit, expected)?;
                (name, len, layout.names.as_slice())
            } else {
                let name = size - data.len();
                let len = plain(data, expected, name - offset)?;
                (name, len, bytes)
            };
            let row = storage::span(offset, name, len, bits, extra);
            let path = row.path(names)?;
            let prev = match previous {
                Some(p) => p.path(names)?,
                None => b"",
            };
            // The shared directory prefix is already ordered and validated.
            // Compare only the remaining names for siblings in a sequential scan.
            if !RANGES {
                prefix = prefix::reuse(prefix, &mut depth, |n| path.get(..n) == prev.get(..n));
            }
            let tail = path.get(prefix..).ok_or_else(bad)?;
            if path.is_empty() {
                if !prev.is_empty() {
                    return Err(bad());
                }
                layout.unnamed = true;
            } else if !validate::ordered(prev.get(prefix..).ok_or_else(bad)?.cmp(tail), previous.map(|p| p.bits), bits)
            {
                return Err(Error::corrupt("unordered index entries"));
            }
            if RANGES {
                directories(&mut layout.directories, &mut active, prev, path, i, total)?;
            } else {
                (prefix, depth) =
                    components::scan(tail, prefix, depth, |s| memchr::memchr2(0, b'/', s)).map_err(component_error)?;
            }
            if row.stage() != 0 {
                layout.conflicts.push(i);
            }
            if prefix::overlap(layout.sparse, prev, || path.starts_with(prev)) {
                return Err(bad());
            }
            layout.sparse |= validate::sparse(mode, extra, row.stage(), path.ends_with(b"/")).ok_or_else(bad)?;
            if RACY && stat.is_racy(mode, time, nanos) {
                layout.racy.push(Slot(layout.owner, i));
            }
            Ok(row)
        })?;
        Ok(layout)
    }
}

#[test]
fn completed_ranges_cover_exactly_the_rows_with_each_directory_prefix() -> Result<()> {
    let paths: &[&[u8]] = &[
        b"a-",
        b"a-/x",
        b"a/child",
        b"a/child",
        b"a/child-x",
        b"a/child/x",
        b"a/child0",
        b"a0",
        b"a0/y",
        b"b/a/",
        b"b/z/x",
        b"b/z/y",
    ];
    let mut dirs = Vec::new();
    let mut active = Vec::new();
    let mut prev: &[u8] = b"";
    for (i, &path) in paths.iter().enumerate() {
        directories(&mut dirs, &mut active, prev, path, i as u32, paths.len() as u32)?;
        prev = path;
    }
    assert_eq!(dirs.len(), 7);
    for (j, d) in dirs.iter().enumerate() {
        let prefix = &paths[d.first as usize][..d.len as usize];
        assert!(prefix.ends_with(b"/"));
        for (k, target) in dirs.iter().enumerate() {
            let dir = &paths[target.first as usize][..target.len as usize - 1];
            assert_eq!(bounds::directory(prefix, dir.len(), |head| head.cmp(dir)), j.cmp(&k));
        }
        for (i, path) in paths.iter().enumerate() {
            assert_eq!((d.first..d.end).contains(&(i as u32)), path.starts_with(prefix), "{prefix:?} at {i}");
        }
    }
    Ok(())
}

#[test]
fn new_ranges_use_absolute_lengths_after_a_partial_stack_close() -> Result<()> {
    let mut dirs = Vec::new();
    let mut active = Vec::new();
    let mut prev: &[u8] = b"";
    for (i, path) in [b"root/a/file".as_slice(), b"root/long/x/leaf", b"root/long/x/next", b"root/long/y/sub/f", b"z"]
        .into_iter()
        .enumerate()
    {
        let old = active.clone();
        directories(&mut dirs, &mut active, prev, path, i as u32, 5)?;
        let lengths: Vec<_> = active.iter().map(|&j| dirs[j].len as usize).collect();
        let expected: Vec<_> = memchr::memchr_iter(b'/', path).map(|j| j + 1).collect();
        assert_eq!(lengths, expected);
        for j in old {
            let shared = path.starts_with(&prev[..dirs[j].len as usize]);
            assert_eq!(active.contains(&j), shared);
            assert_eq!(dirs[j].end, if shared { 5 } else { i as u32 });
        }
        if i == 3 {
            assert_eq!(active, [0, 2, 4, 5]);
        }
        prev = path;
    }
    assert!(active.is_empty());
    let records: Vec<_> = dirs.iter().map(|d| (d.first, d.end, d.len)).collect();
    assert_eq!(records, [(0, 4, 5), (0, 1, 7), (1, 4, 10), (1, 3, 12), (3, 4, 12), (3, 4, 16)]);
    Ok(())
}

#[test]
fn storage_budget_and_span_preserve_the_last_32_bit_coordinate() {
    let max = u32::MAX as usize;
    assert_eq!(storage::budget(max / 8), Some(max - 7));
    assert_eq!(storage::budget(max / 8 + 1), Some(max));
    assert_eq!(storage::budget(max), Some(max));
    if let Some(oversize) = max.checked_add(1) {
        assert_eq!(storage::budget(oversize), None);
    }
    let len = 65_537;
    let row = storage::span(max - 62, max - len, len, 0x6fff, 0x4000);
    assert_eq!(row.offset as usize, max - 62);
    assert_eq!((row.name as usize, row.len as usize), (max - len, len));
    assert_eq!((row.stage(), row.extra), (2, 0x4000));
    assert!(row.path(b"short").is_err());
    assert!(storage::fields(row, b"short", 20).is_none());
}

#[cfg(test)]
fn compact_failure(bytes: &[u8], count: usize, version: u32, at: usize, unsupported: bool, message: &str) {
    use fori_core::{Reason, Sha1};

    let mut data = bytes;
    let Err(error) = Layout::read::<Sha1, false, false>(&mut data, bytes, count, version, Timestamp::default(), false)
    else {
        panic!("accepted invalid rows")
    };
    match error.reason() {
        Reason::Unsupported(s) if unsupported => assert_eq!(s, message),
        Reason::Corrupt(s) if !unsupported => assert_eq!(s, message),
        _ => panic!("unexpected validation error: {error}"),
    }
    assert_eq!(data, &bytes[at..]);
}

#[test]
fn plain_compact_scan_rejects_fields_before_order_and_order_before_the_next_header() {
    // Row one is "b". Row two has extended flags, a reversed name and bad
    // padding. Row three has unsupported flags even after row two is repaired.
    let mut bytes = [0u8; 64 + 72 + 64];
    bytes[61..63].copy_from_slice(b"\x01b");
    let second = 64;
    let third = second + 72;
    bytes[second + 60..second + 65].copy_from_slice(b"\x40\x01\0\x01a");
    bytes[third - 1] = 1;
    bytes[third + 60..].copy_from_slice(b"\x40\0\0\x01");
    let check = |bytes: &[u8], at, unsupported, message: &str| compact_failure(bytes, 3, 3, at, unsupported, message);
    check(&bytes, second + 64, true, "index entry flags");
    bytes[second + 63] = 0;
    check(&bytes, second + 64, false, "malformed index");
    bytes[third - 1] = 0;
    check(&bytes, third, false, "unordered index entries");
    bytes[second + 64] = b'c';
    check(&bytes, bytes.len(), true, "index entry flags");
}

#[test]
fn compact_driver_keeps_the_immediate_stage_and_stops_at_each_plain_boundary() -> Result<()> {
    use super::{Flags, encode};
    use fori_core::Sha1;

    let mut bytes = Vec::new();
    let mut offsets = Vec::new();
    let rows = [(b"d/a".as_slice(), 0), (b"d/b", 1), (b"d/b", 2), (b"d/b", 3), (b"z", 0)];
    for (path, stage) in rows {
        offsets.push(bytes.len());
        let entry = Entry::<Sha1> {
            path,
            stage,
            mode: 0o100644,
            id: Id::null(),
            flags: Flags::default(),
            stat: StatData::default(),
        };
        encode::entry(&mut bytes, entry, false, b"")?;
    }
    offsets.push(bytes.len());
    bytes.extend_from_slice(b"REUC\0\0\0\x01x");
    for (count, &end) in offsets.iter().enumerate() {
        let mut data = bytes.as_slice();
        let layout = Layout::read::<Sha1, false, false>(&mut data, &bytes, count, 2, Timestamp::default(), false)?;
        assert_eq!(data, &bytes[end..]);
        assert_eq!(layout.rows.len(), count);
        for (i, span) in layout.rows.iter().enumerate() {
            assert_eq!(span.offset as usize, offsets[i]);
            assert_eq!((span.path(&bytes)?, span.stage()), rows[i]);
        }
    }
    // Stage two is greater than the first stage, but duplicates its immediate predecessor.
    bytes[offsets[3] + 60] = 0x20;
    compact_failure(&bytes, rows.len(), 2, offsets[4], false, "unordered index entries");
    Ok(())
}

#[test]
fn plain_scan_tracks_relative_padding_across_mixed_headers() -> Result<()> {
    use fori_core::Sha256;

    let long = [b'c'; 4096];
    let paths = [b"aaaaaa".as_slice(), b"bbbb", &long];
    let mut bytes = b"DIRC\0\0\0\x03\0\0\0\x03".to_vec();
    for (i, path) in paths.iter().enumerate() {
        bytes.extend_from_slice(&[0; 24]);
        bytes.extend_from_slice(&[0o100644u32, 0o100755, 0o120000][i].to_be_bytes());
        bytes.extend_from_slice(&[0; 8]);
        bytes.extend_from_slice(&(100 + i as u32).to_be_bytes());
        bytes.extend_from_slice(&[i as u8 + 1; Sha256::LEN]);
        match i {
            0 => bytes.extend_from_slice(&[0x80, 6]),
            1 => bytes.extend_from_slice(&[0x40, 4, 0x40, 0]),
            _ => bytes.extend_from_slice(&[0x0f, 0xff]),
        }
        bytes.extend_from_slice(path);
        bytes.extend_from_slice(if i == 2 { &[0; 6] } else { &[0; 8] });
    }
    let extension = b"REUC\0\0\0\x01x";
    bytes.extend_from_slice(extension);
    let mut data = &bytes[12..];
    let layout = Layout::read::<Sha256, false, false>(&mut data, &bytes, 3, 3, Timestamp::default(), false)?;
    assert_eq!(data, extension);
    assert_eq!(layout.extended, [1]);
    // Revisit the extended row after the saturated name and the short header.
    for i in [2, 0, 1] {
        let row = layout.rows[i];
        assert_eq!(row.offset as usize, 12 + i * 88);
        assert_eq!(row.name, [86, 176, 262][i]);
        assert_eq!(row.len as usize, paths[i].len());
        let next = layout.rows.get(i + 1).map_or(bytes.len() - extension.len(), |r| r.offset as usize);
        assert_eq!(next - (row.name + row.len) as usize, [8, 8, 6][i]);
        let entry = row.entry::<Sha256>(&bytes, row.path(&bytes)?, i == 2)?;
        assert_eq!(entry.path, paths[i]);
        assert_eq!(entry.id.as_bytes(), &[i as u8 + 1; Sha256::LEN]);
        assert_eq!(entry.stat.size, 100 + i as u32);
        assert_eq!(entry.mode, [0o100644, 0o100755, 0o120000][i]);
        assert_eq!(entry.flags.assume_valid, i == 0);
        assert_eq!(entry.flags.skip_worktree, i == 1);
        assert_eq!(entry.flags.fsmonitor_valid, i == 2);
    }
    bytes[12 + 2 * 88 - 1] = 1;
    let mut data = &bytes[12..];
    assert!(Layout::read::<Sha256, false, false>(&mut data, &bytes, 3, 3, Timestamp::default(), false).is_err());
    assert_eq!(data, &bytes[12 + 88 + 76..]);
    Ok(())
}

#[test]
fn compressed_compact_scan_checks_the_last_length_before_stage_order_and_later_flags() {
    // The third row can strip two bytes from the arena, but not from "b".
    let mut bytes = Vec::new();
    for (bits, field) in [(4u16, b"\0a/zz\0".as_slice()), (0x1001, b"\x04b\0")] {
        bytes.extend_from_slice(&[0; 60]);
        bytes.extend_from_slice(&bits.to_be_bytes());
        bytes.extend_from_slice(field);
    }
    let third = bytes.len();
    bytes.extend_from_slice(&[0; 60]);
    bytes.extend_from_slice(b"\x10\x02\x02\0");
    let fourth = bytes.len();
    bytes.extend_from_slice(&[0; 60]);
    bytes.extend_from_slice(b"\x40\0\0\x01");
    compact_failure(&bytes, 4, 4, third + 63, false, "malformed index");
    bytes[third + 62] = 0; // Reusing the entire path exposes the wrong declared length.
    compact_failure(&bytes, 4, 4, fourth, false, "malformed index");
    bytes[third + 61] = 1;
    compact_failure(&bytes, 4, 4, fourth, false, "unordered index entries");
    bytes[third + 60] = 0x20;
    compact_failure(&bytes, 4, 4, bytes.len(), true, "index entry flags");
}

#[test]
fn collection_keeps_the_owned_arena_and_failed_cursor_without_appending_a_row() {
    let fields = b"\0dir/aa\0\0\0\x02b\0\x05z\0\x02bad\0";
    let mut cursor = (fields.as_slice(), Vec::new());
    let mut rows = Vec::new();
    let result = scan::collect(5, &mut rows, &mut cursor, |i, prev: Option<(usize, usize)>, (data, names)| {
        let previous = prev.map_or(0, |(_, len)| len);
        compressed(data, names, previous, 24, [6, 6, 5, 1, 3][i as usize])
    });
    assert!(matches!(result, Err(e) if matches!(e.reason(), fori_core::Reason::Corrupt(_))));
    assert_eq!(cursor.0, b"bad\0");
    assert_eq!(cursor.1, b"dir/aadir/aadir/bz");
    assert_eq!(rows, [(0, 6), (6, 6), (12, 5), (17, 1)]);
    for (i, expected) in [(3, b"z".as_slice()), (1, b"dir/aa"), (2, b"dir/b"), (0, b"dir/aa")] {
        let (start, len) = rows[i];
        assert_eq!(name::path(&cursor.1, start, len), Some(expected));
    }
}

#[test]
fn compressed_scan_keeps_each_stage_id_and_uses_only_the_last_length() -> Result<()> {
    use fori_core::Sha1;

    let mut bytes = b"DIRC\0\0\0\x04\0\0\0\x05".to_vec();
    let mut offsets = Vec::new();
    for (i, (bits, field)) in
        [(0x1006u16, b"\0dir/aa\0".as_slice()), (0x6006, b"\0\0"), (0x3006, b"\0\0"), (5, b"\x02b\0"), (1, b"\x05z\0")]
            .into_iter()
            .enumerate()
    {
        offsets.push(bytes.len());
        bytes.extend_from_slice(&[0; 36]);
        bytes.extend_from_slice(&(100 + i as u32).to_be_bytes());
        bytes.extend_from_slice(&[i as u8 + 1; Sha1::LEN]);
        bytes.extend_from_slice(&bits.to_be_bytes());
        if i == 1 {
            bytes.extend_from_slice(&[0x40, 0]);
        }
        bytes.extend_from_slice(field);
    }
    let extension = b"REUC\0\0\0\x01x";
    bytes.extend_from_slice(extension);
    let mut data = &bytes[12..];
    let layout = Layout::read::<Sha1, true, false>(&mut data, &bytes, 5, 4, Timestamp::default(), false)?;
    assert_eq!(data, extension);
    assert_eq!(layout.conflicts, [0, 1, 2]);
    assert_eq!(layout.extended, [1]);
    assert_eq!(layout.names, b"dir/aadir/aadir/aadir/bz");
    // Repeated paths have different arena starts, stat words, flags and IDs.
    // Reproject out of order so no previous cursor can supply the answer.
    let paths = [b"dir/aa".as_slice(), b"dir/aa", b"dir/aa", b"dir/b", b"z"];
    for i in [4, 1, 3, 0, 2] {
        let path = paths[i];
        let row = layout.rows[i];
        assert_eq!(row.offset as usize, offsets[i]);
        assert_eq!(row.name, [0, 6, 12, 18, 23][i]);
        assert_eq!(row.len as usize, path.len());
        let entry = row.entry::<Sha1>(&bytes, row.path(&layout.names)?, false)?;
        assert_eq!(entry.path, path);
        assert_eq!(entry.stat.size, 100 + i as u32);
        assert_eq!(entry.flags.skip_worktree, i == 1);
        assert_eq!(entry.stage, [1, 2, 3, 0, 0][i]);
        assert_eq!(entry.id.as_bytes(), &[i as u8 + 1; Sha1::LEN]);
    }
    // Six fits the earlier stages, but not the immediately preceding name.
    let strip = offsets[4] + 42 + Sha1::LEN;
    bytes[strip] = 6;
    let mut data = &bytes[12..];
    assert!(Layout::read::<Sha1, true, false>(&mut data, &bytes, 5, 4, Timestamp::default(), false).is_err());
    assert_eq!(data, &bytes[strip + 1..]);
    Ok(())
}

#[test]
fn compact_validation_stops_at_the_first_row_and_checks_order_before_depth() -> Result<()> {
    use super::{Flags, encode};
    use fori_core::{Reason, Sha1};

    let tree = "a/".repeat(128);
    let reversed = "0/".repeat(129);
    let child = format!("{tree}b/");
    let shallow = format!("{tree}b");
    for (path, expected) in [
        (reversed.as_str(), "unordered index entries"),
        (child.as_str(), "index nesting exceeds 128 levels"),
        (shallow.as_str(), "malformed index"),
    ] {
        let mut bytes = Vec::new();
        let mut previous = b"".as_slice();
        for name in [tree.as_bytes(), path.as_bytes()] {
            let first = previous.is_empty();
            let entry = Entry::<Sha1> {
                path: name,
                mode: if first { 0o040000 } else { 0o100644 },
                id: Id::null(),
                flags: Flags { skip_worktree: first, ..Flags::default() },
                stage: 0,
                stat: StatData::default(),
            };
            encode::entry(&mut bytes, entry, true, previous)?;
            previous = name;
        }
        // A third, malformed row must remain unread after any second-row failure.
        let unread = [0xff; 64];
        bytes.extend_from_slice(&unread);
        let mut data = bytes.as_slice();
        let Err(error) = Layout::read::<Sha1, false, false>(&mut data, &bytes, 3, 4, Timestamp::default(), false)
        else {
            panic!("accepted invalid row")
        };
        match error.reason() {
            Reason::Unsupported(s) if path == child => assert_eq!(s, expected),
            Reason::Corrupt(s) if path != child => assert_eq!(s, expected),
            _ => panic!("unexpected validation error: {error}"),
        }
        assert_eq!(data, unread);
    }
    Ok(())
}

#[test]
fn scan_stops_at_the_extension_or_the_first_invalid_strip() -> Result<()> {
    use fori_core::Sha1;

    let mut bytes = Vec::new();
    let mut starts = Vec::new();
    for (field, len) in [(b"\0dir/a\0".as_slice(), 5), (b"\x01bb\0", 6), (b"\x02c\0", 5)] {
        starts.push(bytes.len());
        bytes.extend_from_slice(&[0; 40 + Sha1::LEN]);
        bytes.extend_from_slice(&[0, len]);
        bytes.extend_from_slice(field);
    }
    let extension = b"REUC\0\0\0\x01x";
    bytes.extend_from_slice(extension);
    let read = |data: &mut &[u8], count| {
        Layout::read::<Sha1, true, false>(data, &bytes, count, 4, Timestamp::default(), false)
    };
    let mut data = bytes.as_slice();
    assert!(read(&mut data, 4).is_err());
    assert_eq!(data, bytes);
    let layout = read(&mut data, 3)?;
    assert_eq!(data, extension);
    assert_eq!(layout.rows.len(), 3);
    for (i, path) in [b"dir/a".as_slice(), b"dir/bb", b"dir/c"].into_iter().enumerate() {
        assert_eq!(layout.rows[i].offset as usize, starts[i]);
        assert_eq!(layout.rows[i].path(&layout.names)?, path);
    }
    let strip = starts[1] + 42 + Sha1::LEN;
    bytes[strip] = 6;
    let mut data = bytes.as_slice();
    assert!(Layout::read::<Sha1, true, false>(&mut data, &bytes, 3, 4, Timestamp::default(), false).is_err());
    assert_eq!(data, &bytes[strip + 1..]);
    Ok(())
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
fn header_stops_after_complete_flag_words_and_leaves_the_name_unread() -> Result<()> {
    for width in [20, 32] {
        let mut row = vec![0; 40 + width];
        row[24..28].copy_from_slice(&0o100755u32.to_be_bytes());
        row[39] = 13;
        row[40] = 0x80;
        row[39 + width] = 0xff;
        let primary = row.len() + 2;
        row.extend_from_slice(b"\xe0\x01\x40\0a\0next");
        for cut in 0..primary + 2 {
            let mut data = &row[..cut];
            assert!(matches!(header::read(&mut data, width, u32::from_be_bytes), Err(fixed::Failure::Truncated)));
            assert_eq!(data, if cut < primary { &row[..cut] } else { &row[primary..cut] });
        }
        let mut data = row.as_slice();
        let fields = header::read(&mut data, width, u32::from_be_bytes).map_err(|_| bad())?;
        assert_eq!(fields.id, &row[40..40 + width]);
        assert_eq!((fields.stat.size, fields.mode, fields.bits, fields.extra), (13, 0o100755, 0xe001, 0x4000));
        assert_eq!(data, b"a\0next");
        row[primary + 1] = 1;
        let mut data = row.as_slice();
        assert!(matches!(header::read(&mut data, width, u32::from_be_bytes), Err(fixed::Failure::Unsupported)));
        assert_eq!(data, b"a\0next");
    }
    Ok(())
}

#[test]
fn plain_sentinel_requires_a_complete_long_name_and_preserves_the_cursor_on_error() -> Result<()> {
    for header in [62, 64, 74, 76] {
        for len in [4094usize, 4095, 4096] {
            let mut field = vec![b'x'; len];
            let end = (header + len + 1).next_multiple_of(8) - header;
            field.resize(end, 0);
            field.extend_from_slice(b"next\0");
            for cut in len..end {
                let mut data = &field[..cut];
                assert!(plain(&mut data, 4095, header).is_err());
                assert_eq!(data, &field[..cut]);
            }
            let mut data = field.as_slice();
            if len < 4095 {
                assert!(plain(&mut data, 4095, header).is_err());
                assert_eq!(data, field);
            }
            assert_eq!(plain(&mut data, len.min(4095), header)?, len);
            assert_eq!(data, b"next\0");
            if end > len + 1 {
                field[end - 1] = 1;
                let mut data = field.as_slice();
                assert!(plain(&mut data, len.min(4095), header).is_err());
                assert_eq!(data, field);
            }
        }
    }
    Ok(())
}

#[test]
fn compressed_name_failures_stop_at_the_offending_field_without_appending() -> Result<()> {
    let mut names = vec![b'x'; 129];
    for (encoded, rest) in [
        (&b"\x80"[..], &b""[..]),
        (b"\x80\x01bad\0next", b"bad\0next"),
        (b"\x80\0missing", b"missing"),
        (b"\x01missing", b"missing"),
    ] {
        let mut data = encoded;
        let error = compressed(&mut data, &mut names, 128, 258, 1).unwrap_err();
        assert!(matches!(error.reason(), fori_core::Reason::Corrupt(_)));
        assert_eq!(data, rest);
        assert_eq!(names, [b'x'; 129]);
    }
    let mut data = b"\x80\0a\0\0\0next".as_slice();
    assert_eq!(compressed(&mut data, &mut names, 128, 131, 1)?, (129, 1));
    assert_eq!(compressed(&mut data, &mut names, 1, 131, 1)?, (130, 1));
    assert_eq!(&names[129..], b"aa");
    assert_eq!(data, b"next");
    Ok(())
}

#[test]
fn compressed_spans_survive_empty_names_restarts_and_late_failure() -> Result<()> {
    let mut names = Vec::new();
    let mut spans = Vec::new();
    let mut previous = 0;
    let mut input = b"\0dir/a\0\x01b\0\0\0\x05\0\0sub/c\0\x01d\0\x06bad\0".as_slice();
    let paths = [&b"dir/a"[..], b"dir/b", b"dir/b", b"", b"sub/c", b"sub/d"];
    let limit = paths.iter().map(|p| p.len()).sum();
    for path in paths {
        let (start, len) = compressed(&mut input, &mut names, previous, limit, path.len())?;
        assert_eq!(start + len, names.len());
        spans.push((start, len));
        previous = len;
    }
    assert!(compressed(&mut input, &mut names, previous, limit, 3).is_err());
    assert_eq!(input, b"bad\0");
    assert_eq!(names.len(), limit);
    for ((start, len), path) in spans.into_iter().zip(paths) {
        assert_eq!(name::path(&names, start, len), Some(path));
    }
    Ok(())
}

#[test]
fn compressed_length_mismatch_never_appends_the_rejected_path() -> Result<()> {
    let mut names = vec![b'x'; 4094];
    for (suffix, declared) in [(&b""[..], 4095), (b"y", 1), (b"yz", 4094)] {
        let mut field = vec![0];
        field.extend_from_slice(suffix);
        field.extend_from_slice(b"\0next");
        let mut data = field.as_slice();
        let error = compressed(&mut data, &mut names, 4094, 8190, declared).unwrap_err();
        assert!(matches!(error.reason(), fori_core::Reason::Corrupt(_)));
        assert_eq!(data, b"next");
        assert_eq!(names, [b'x'; 4094]);
    }
    let mut data = b"\0yz\0next".as_slice();
    let error = compressed(&mut data, &mut names, 4094, 8189, 2).unwrap_err();
    assert!(matches!(error.reason(), fori_core::Reason::Unsupported(_)));
    assert_eq!(names.len(), 4094);
    let mut data = b"\0yz\0next".as_slice();
    assert_eq!(compressed(&mut data, &mut names, 4094, 8190, 4095)?, (4094, 4096));
    assert_eq!(&names[8188..], b"yz");
    assert_eq!(data, b"next");
    Ok(())
}

#[test]
fn compressed_name_uses_only_the_last_prefix_and_fits_exactly() -> Result<()> {
    let mut names = b"olderdir/a".to_vec();
    let mut data = b"\x01b\0next".as_slice();
    let error = compressed(&mut data, &mut names, 5, 14, 5).unwrap_err();
    assert!(matches!(error.reason(), fori_core::Reason::Unsupported(_)));
    assert_eq!(data, b"next");
    assert_eq!(names, b"olderdir/a");
    let mut data = b"\x01b\0next".as_slice();
    let (start, len) = compressed(&mut data, &mut names, 5, 15, 5)?;
    assert_eq!(name::path(&names, start, len), Some(b"dir/b".as_slice()));
    assert_eq!(names, b"olderdir/adir/b");
    assert_eq!(data, b"next");
    assert_eq!(name::path(&names, start, usize::MAX), None);
    Ok(())
}
