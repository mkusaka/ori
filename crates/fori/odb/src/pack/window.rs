#[cfg(test)]
mod continuation;
#[cfg(test)]
mod slots;
use super::Region;
use fori_core::{HashKind, Id};
use std::io::{self, BufRead, Read};
use std::os::unix::fs::FileExt;
use zlib_rs::Inflate;

/// The window belongs to one reader, not to the file descriptor. A nearby
/// request can start anywhere in the last pread, even before the last cursor.
#[derive(Default)]
pub(super) struct Window<H: HashKind> {
    pack: Option<Id<H>>,
    stamp: Option<crate::index::PackStamp>,
    start: u64,
    bytes: Span,
    previous: Option<(u64, Span)>,
    blocks: Blocks,
    pub(super) display_bodies: bool,
}

/// Initialized storage may outlive a clipped read; only `used` bytes are current.
#[derive(Default)]
struct Span {
    storage: Vec<u8>,
    used: usize,
}

impl Span {
    fn room(&mut self, len: usize) -> &mut [u8] {
        if self.storage.len() < len {
            self.storage.resize(len, 0);
        }
        &mut self.storage[..len]
    }

    fn capacity(&self) -> usize {
        self.storage.capacity()
    }

    fn extend_from_slice(&mut self, data: &[u8]) {
        let start = self.used;
        let end = start + data.len();
        self.room(end)[start..].copy_from_slice(data);
        self.used = end;
    }

    fn read_exact(&mut self, region: Region<'_>) -> io::Result<()> {
        let Region { file, pos, end } = region;
        let len = (end - pos) as usize;
        match refill(Region { file, pos, end }, self, len, 0, 0) {
            Ok(_) => (),
            Err(err) if err.kind() == io::ErrorKind::Interrupted => (),
            Err(err) => return Err(err),
        }
        // Retry partial reads as read_exact_at did. Never publish a hole.
        let filled = self.used;
        if filled != len {
            self.used = 0;
            file.read_exact_at(&mut self.room(len)[filled..], pos + filled as u64)?;
            self.used = len;
        }
        Ok(())
    }
}

impl From<Vec<u8>> for Span {
    fn from(storage: Vec<u8>) -> Self {
        Self { used: storage.len(), storage }
    }
}

impl std::ops::Deref for Span {
    type Target = [u8];

    fn deref(&self) -> &[u8] {
        &self.storage[..self.used]
    }
}

impl std::ops::DerefMut for Span {
    fn deref_mut(&mut self) -> &mut [u8] {
        &mut self.storage[..self.used]
    }
}

/// Many jumps mean that most of the pack is wanted in another order. Then keep
/// whole blocks: a system call for each object costs more than its bytes.
#[derive(Default)]
struct Blocks {
    misses: usize,
    kept: std::collections::HashMap<u64, Span>,
    order: std::collections::VecDeque<u64>,
}
impl Blocks {
    const SIZE: u64 = 64 * 1024;
    const PATIENCE: usize = 128;
    // ponytail: first in, first out, 64 MiB for each pack and reader.
    const LIMIT: usize = 1024;

    fn load<H: HashKind>(&mut self, region: &Region<'_>, pack: Option<Id<H>>, limit: usize) -> bool {
        let block = region.pos / Self::SIZE;
        if self.kept.contains_key(&block) {
            return true;
        }
        let mut bytes = Span::default();
        if self.order.len() >= limit
            && let Some(old) = self.order.pop_front()
        {
            bytes = self.kept.remove(&old).unwrap_or_default();
        }
        let start = block * Self::SIZE;
        let len = (region.end - start).min(Self::SIZE) as usize;
        if bytes.read_exact(Region { pos: start, end: start + len as u64, ..*region }).is_err() {
            return false;
        }
        if super::trace_ranges()
            && let Some(pack) = pack
        {
            fori_core::trace::number("odb", "pack_block", format_args!("{pack} {start} {}", bytes.len()));
        }
        self.kept.insert(block, bytes);
        self.order.push_back(block);
        true
    }
    fn span(&self, region: &Region<'_>) -> &[u8] {
        let bytes = self.kept.get(&(region.pos / Self::SIZE)).map_or(&[][..], |span| &**span);
        let bytes = bytes.get((region.pos % Self::SIZE) as usize..).unwrap_or_default();
        &bytes[..bytes.len().min(usize::try_from(region.end - region.pos).unwrap_or(usize::MAX))]
    }
}
#[derive(Default)]
pub(super) struct Scratch<H: HashKind> {
    pub(super) windows: Windows<H>,
    pub(super) state: Option<Inflate>,
    pub(super) tree_work: Option<Box<super::TreeWork>>,
    pub(super) fsck: bool,
    pub(super) failed_tree: Option<(Id<H>, Vec<u8>)>,
    pub(super) loose_path: std::path::PathBuf,
    pub(super) output: Vec<u8>,
    pub(super) delta: Vec<u8>,
    pub(super) result: Vec<u8>,
    pub(super) chain: Vec<(u64, u64, u64)>,
    pub(super) seen: super::offsets::Offsets,
}
const PAGE: usize = 4096;

pub(super) const PINNED: usize = 64;

// A late catalog hit shouldn't allocate a Window for each earlier miss.
// The final slot is shared by unpinned packs, as before.
pub(super) struct Windows<H: HashKind> {
    positions: [u8; PINNED + 1],
    active: Vec<Window<H>>,
}

impl<H: HashKind> Default for Windows<H> {
    fn default() -> Self {
        Self { positions: [u8::MAX; PINNED + 1], active: Vec::new() }
    }
}

impl<H: HashKind> Windows<H> {
    pub(super) fn slot(&mut self, slot: usize) -> fori_core::Result<&mut Window<H>> {
        let position = self.positions.get_mut(slot).ok_or_else(super::invalid)?;
        if *position == u8::MAX {
            const { assert!(PINNED < u8::MAX as usize) };
            if self.active.is_empty() || self.active.len() == PINNED {
                self.active.reserve_exact(1);
            }
            *position = self.active.len() as u8;
            self.active.push(Window::default());
        }
        self.active.get_mut(*position as usize).ok_or_else(super::invalid)
    }

    #[cfg(test)]
    pub(super) fn len(&self) -> usize {
        self.active.len()
    }
}

// Join only contiguous reads: the requested first page and one or both
// framing checks. Don't bridge a gap to a random object in the middle.
fn opening_range<H: HashKind>(pos: u64, end: u64) -> Option<std::ops::Range<u64>> {
    if !(12..end).contains(&pos) {
        return None;
    }
    let first = pos == 12;
    let last = end - pos <= PAGE as u64;
    if first || last {
        let start = if first { 0 } else { pos };
        let stop = if last { end.checked_add(H::LEN as u64)? } else { pos + PAGE as u64 };
        Some(start..stop)
    } else {
        None
    }
}

impl<H: HashKind> Window<H> {
    pub(super) fn opening(&self, region: Region<'_>) -> Option<Vec<u8>> {
        // Never displace a warmed window on a refresh or an unpinned reopen.
        if self.pack.is_some() {
            return None;
        }
        let range = opening_range::<H>(region.pos, region.end)?;
        let mut bytes = Span::default();
        // A speculative payload failure must not turn a readable header
        // into a pack error. Fall back to the original independent reads.
        bytes.read_exact(Region { pos: range.start, end: range.end, ..region }).ok()?;
        Some(bytes.storage)
    }

    pub(super) fn seed(&mut self, pack: Id<H>, stamp: &crate::index::PackStamp, pos: u64, bytes: Vec<u8>) {
        self.bind(stamp);
        self.pack = Some(pack);
        self.start = pos;
        self.bytes = bytes.into();
        self.previous = None;
        self.blocks = Blocks::default();
        self.trace(pos, self.bytes.len());
    }

    fn trace(&self, start: u64, loaded: usize) {
        if super::trace_ranges()
            && let Some(pack) = self.pack
        {
            fori_core::trace::number("odb", "pack_window", format_args!("{pack} {start} {loaded}"));
        }
    }

    // A new descriptor can have the same trailer but different contents.
    pub(super) fn bind(&mut self, stamp: &crate::index::PackStamp) -> bool {
        if self.stamp.as_ref() == Some(stamp) {
            return false;
        }
        self.stamp = Some(stamp.clone());
        self.pack = None;
        self.blocks = Blocks::default();
        true
    }

    pub(super) fn cursor<'a>(&'a mut self, pack: Id<H>, region: Region<'a>) -> Cursor<'a, H> {
        if self.pack != Some(pack) {
            self.pack = Some(pack);
            self.bytes.used = 0;
            self.previous = None;
            self.blocks = Blocks::default();
        }
        Cursor { window: self, region, refills: None, tree_span: None }
    }
}
pub(super) struct Cursor<'a, H: HashKind> {
    window: &'a mut Window<H>,
    pub(super) region: Region<'a>,
    pub(super) refills: Option<&'a mut super::decode_work::Refills>,
    tree_span: Option<u16>,
}
// After slot selection the buffer about to be overwritten may already
// cover one edge of the new span. Keep that edge in its final position.
fn overlap(bytes: &mut Span, old: u64, start: u64, pos: u64, len: usize) -> (usize, usize) {
    if bytes.is_empty() {
        return (0, 0);
    }
    if old <= start {
        let skip = start - old;
        if skip < bytes.len() as u64 {
            let keep = bytes.len() - skip as usize;
            if keep as u64 <= pos - start {
                bytes.copy_within(skip as usize.., 0);
                return (keep, 0);
            }
        }
    } else if pos < old && old - start < len as u64 {
        let offset = (old - start) as usize;
        let keep = len - offset;
        // A clipped span leaving another hole would cost an extra read.
        if keep <= bytes.len() {
            bytes.room(len).copy_within(..keep, offset);
            return (0, keep);
        }
    }
    (0, 0)
}

// Keep the allocation policy separate from the read limit: a reused scan
// buffer can extend beyond both a random probe and the pinned payload end.
fn refill(region: Region<'_>, bytes: &mut Span, capacity: usize, retained: usize, suffix: usize) -> io::Result<usize> {
    let available = usize::try_from(region.end - region.pos).unwrap_or(usize::MAX);
    let limit = capacity.min(retained.saturating_add(available));
    bytes.used = 0;
    if suffix == 0 {
        if bytes.capacity() < capacity {
            bytes.storage.reserve_exact(capacity - bytes.storage.len());
        }
        if bytes.capacity() == limit && bytes.storage.len() < limit {
            bytes.storage.truncate(retained);
            rustix::io::pread(region.file, rustix::buffer::spare_capacity(&mut bytes.storage), region.pos)?;
            bytes.used = bytes.storage.len();
            return Ok(0);
        }
    }
    let stop = limit - suffix;
    let n = rustix::io::pread(region.file, &mut bytes.room(limit)[retained..stop], region.pos)?;
    // Never splice a cached suffix across a short read.
    if retained + n != stop {
        bytes.used = retained + n;
        return Ok(0);
    }
    bytes.used = limit;
    Ok(suffix)
}

impl<H: HashKind> Cursor<'_, H> {
    // Leave the initial page plus at least 1 KiB for expansion. This is a
    // read-ahead hint, never a bound on compressed input or decoded output.
    pub(super) fn tree_body(&mut self, size: u64) {
        self.tree_span = if size <= 11 * 1024 {
            Some(16 * 1024)
        } else if size <= 27 * 1024 {
            Some(32 * 1024)
        } else {
            None
        };
    }

    // Limit hits to this cursor's region without changing either span.
    pub(super) fn current_span(&self) -> &[u8] {
        let pos = self.region.pos;
        let skip = pos.wrapping_sub(self.window.start);
        if skip >= self.window.bytes.len() as u64 {
            return &[];
        }
        let tail = &self.window.bytes[skip as usize..];
        let len = self.region.end.saturating_sub(pos).min(tail.len() as u64);
        &tail[..len as usize]
    }
}
impl<H: HashKind> BufRead for Cursor<'_, H> {
    fn fill_buf(&mut self) -> io::Result<&[u8]> {
        let pos = self.region.pos;
        let w = &mut self.window;
        if pos >= self.region.end {
            return Ok(&[]);
        }
        if pos.wrapping_sub(w.start) < w.bytes.len() as u64 {
            return Ok(self.current_span());
        }
        let tree_span = self.tree_span.take();
        if let Some((start, bytes)) = &mut w.previous
            && pos.wrapping_sub(*start) < bytes.len() as u64
        {
            std::mem::swap(bytes, &mut w.bytes);
            std::mem::swap(start, &mut w.start);
            return Ok(self.current_span());
        }
        let w = &mut self.window;
        w.blocks.misses += usize::from(pos.abs_diff(w.start) > 2 * Blocks::SIZE);
        let block = pos / Blocks::SIZE;
        let wide = w.blocks.misses > Blocks::PATIENCE;
        // A second probe outside a small page in the same block justifies
        // reading that block. Keep it for later subtrees and delta bases.
        let nearby = w.display_bodies && w.bytes.len() == PAGE && w.start / Blocks::SIZE == block;
        let cached = !wide && w.display_bodies && w.blocks.kept.contains_key(&block);
        if (wide || nearby || cached) && w.blocks.load(&self.region, w.pack, if wide { Blocks::LIMIT } else { 128 }) {
            return Ok(w.blocks.span(&self.region));
        }
        // Consecutive reads are a scan or a large object. A jump is often
        // a tree followed by its parent just before it in the same page.
        const SCAN: usize = 65536;
        // A miss just beyond the other span can continue that stream.
        if pos.abs_diff(w.start) > (2 * SCAN) as u64
            && let Some((start, bytes)) = &mut w.previous
            && !bytes.is_empty()
            && pos.wrapping_sub(*start).saturating_sub(bytes.len() as u64) < PAGE as u64
        {
            std::mem::swap(bytes, &mut w.bytes);
            std::mem::swap(start, &mut w.start);
        }
        let used = w.bytes.len();
        let sequential = used != 0 && pos.wrapping_sub(w.start).saturating_sub(used as u64) < PAGE as u64;
        let tail = w.start.saturating_add(used as u64) == self.region.end;
        let small_tail = tail && self.region.end <= SCAN as u64 && (used == PAGE || w.bytes.capacity() >= SCAN);
        let promoted = used > PAGE || small_tail;
        let reach = if promoted { SCAN } else { PAGE };
        let backward = used != 0 && pos < w.start && w.start - pos < reach as u64;
        // Two adjacent backwards misses establish a descending walk even away from EOF.
        let descending = backward
            && w.previous.as_ref().is_some_and(|(start, _)| *start > w.start && *start - w.start <= (2 * PAGE) as u64);
        // A large allocation from an earlier scan is not evidence of locality after a jump.
        let nearby = used != 0 && w.start.abs_diff(pos) <= (2 * SCAN) as u64;
        let scan = sequential || nearby && promoted || backward && used == PAGE && (tail || descending);
        // A subtree can precede its blobs. Keep the higher span across a descending scan.
        let keep_scan = scan && backward && w.start >= SCAN as u64 && self.region.end > (2 * SCAN) as u64;
        let mut start = if keep_scan {
            w.start - SCAN as u64
        } else if scan && backward {
            // Leave a page ahead for this object and cover earlier siblings.
            pos.saturating_sub((SCAN - PAGE) as u64)
        } else if !scan && backward && tail {
            pos.min(self.region.end.saturating_sub(PAGE as u64))
        } else if !scan && used != 0 {
            pos & !(PAGE as u64 - 1)
        } else {
            pos
        };
        let mut capacity = if scan { SCAN } else { PAGE };
        let mut retained = 0;
        let distant_scan = scan
            && w.previous
                .as_ref()
                .is_some_and(|(other, bytes)| bytes.len() > PAGE && other.abs_diff(start) > (2 * SCAN) as u64);
        // A jump between disjoint promoted spans can alternate indefinitely.
        // Reuse the second slot unless it already serves a distant scan.
        let keep_jump = scan && promoted && !sequential && !backward && !distant_scan;
        if sequential
            && w.start == 12
            && w.previous.is_none()
            && pos - w.start == used as u64
            && self.region.end - w.start <= SCAN as u64
        {
            // The entire continuation fits beside the first page. Keep it
            // for backward probes, without pulling in a gap or another slot.
            retained = used;
            capacity = (self.region.end - w.start) as usize;
        } else if let Some(span) = tree_span
            && sequential
            && used == PAGE
            && pos - w.start == PAGE as u64
            && self.region.end - w.start > SCAN as u64
            && (w.previous.is_none() || distant_scan)
        {
            // A tree crossing one random page isn't necessarily a scan.
            retained = PAGE;
            capacity = usize::from(span);
        } else if backward && small_tail {
            // The whole pack fits. Keep the tail and read only its missing prefix.
            capacity = w.start as usize;
            w.previous = Some((w.start, std::mem::take(&mut w.bytes)));
        } else if w.start == 0 && used == SCAN && self.region.end <= (2 * SCAN) as u64 {
            // A backward scan reached the beginning. Batch queries can now
            // alternate between this prefix and the rest of a two-window pack.
            start = SCAN as u64;
            capacity = self.region.end as usize - SCAN;
            w.previous = Some((w.start, std::mem::take(&mut w.bytes)));
        } else if scan && !keep_scan && !keep_jump {
            // A continuation may run into the other stream. Stop at the
            // join only if the whole remaining read is already resident.
            let stop = start.saturating_add(SCAN as u64).min(self.region.end);
            if sequential
                && let Some((other, bytes)) = &w.previous
                && start < *other
                && *other < stop
                && stop - *other <= bytes.len() as u64
            {
                capacity = (*other - start) as usize;
            } else if sequential
                && used == SCAN
                && start == w.start + SCAN as u64
                && let Some((other, bytes)) = &mut w.previous
                && !bytes.is_empty()
                && bytes.len() < SCAN
                && bytes.capacity() >= SCAN
                && other.checked_add(bytes.len() as u64) == Some(w.start)
            {
                // A body continued beyond the joined spans. Compact once into
                // the lower slot's spare room instead of evicting both spans.
                retained = bytes.len();
                let move_up_to = SCAN - retained;
                bytes.extend_from_slice(&w.bytes[..move_up_to]);
                w.bytes.copy_within(move_up_to.., 0);
            } else if !distant_scan {
                w.previous = None;
            }
        } else if keep_scan
            || promoted
            || backward
            || used != 0
                && (pos < w.start || w.previous.is_some())
                && w.previous.as_ref().is_none_or(|(_, bytes)| bytes.len() <= PAGE)
        {
            // Keep a displaced scan across isolated probes, replacing the smaller span first.
            let (old_start, old) = w.previous.get_or_insert_with(|| (0, Span::default()));
            std::mem::swap(old, &mut w.bytes);
            std::mem::swap(old_start, &mut w.start);
        }
        let mut suffix = 0;
        if retained == 0 {
            let len = (capacity as u64).min(self.region.end - start) as usize;
            (retained, suffix) = overlap(&mut w.bytes, w.start, start, pos, len);
            start += retained as u64;
            // An aligned probe can end inside the first unaligned page.
            // Keep a full page so the next descending probe still promotes.
            if !scan
                && backward
                && retained == 0
                && suffix == 0
                && let Some((other, bytes)) = &w.previous
                && pos < *other
                && *other - start < len as u64
                && let Some(tail) = bytes.get(..len - (*other - start) as usize)
            {
                suffix = tail.len();
                w.bytes.room(len)[len - suffix..].copy_from_slice(tail);
            }
            if suffix != 0 {
                capacity = len;
            }
        }
        loop {
            let clock = self.refills.as_ref().map(|_| std::time::Instant::now());
            suffix = refill(Region { pos: start, ..self.region }, &mut w.bytes, capacity, retained, suffix)?;
            w.start = start - retained as u64;
            let loaded = w.bytes.len() - retained - suffix;
            if let (Some(work), Some(clock)) = (&mut self.refills, clock) {
                work.calls += 1;
                work.bytes += loaded as u64;
                work.elapsed += clock.elapsed();
            }
            w.trace(start, loaded);
            let offset = (pos - start) as usize;
            if offset == 0 || offset < loaded {
                return Ok(&w.bytes[retained + offset..]);
            }
            // A short pread of the page prefix says nothing about the target.
            // The retained prefix belongs to the old start, not this retry.
            retained = 0;
            start = pos;
        }
    }
    fn consume(&mut self, n: usize) {
        self.region.pos = self.region.pos.saturating_add(n as u64);
    }
}
#[test]
fn nearby_display_probes_keep_an_aligned_block_across_cursors() -> std::io::Result<()> {
    use fori_core::Sha1;
    let file = std::fs::File::open(std::env::current_exe()?)?;
    let end = 4 * Blocks::SIZE;
    let nearby = 6 * PAGE as u64;
    let mut expected = [0];
    file.read_exact_at(&mut expected, nearby)?;
    let mut window = Window::<Sha1> { display_bodies: true, ..Default::default() };
    let id = Id::null();
    let probe = |window: &mut Window<Sha1>, pos| -> std::io::Result<u8> {
        Ok(window.cursor(id, Region { file: &file, pos, end }).fill_buf()?[0])
    };
    probe(&mut window, 12)?;
    assert!(window.blocks.kept.is_empty());
    assert_eq!(probe(&mut window, nearby)?, expected[0]);
    assert_eq!(window.blocks.kept.get(&0).map(|b| b.len()), Some(Blocks::SIZE as usize));
    probe(&mut window, 3 * Blocks::SIZE)?;
    assert_eq!(probe(&mut window, nearby)?, expected[0]);
    assert_eq!(window.blocks.kept.len(), 1);
    Ok(())
}

#[test]
fn opening_only_joins_the_requested_page_to_adjacent_frames() {
    fn check<H: HashKind>() {
        let hash = H::LEN as u64;
        let page = PAGE as u64;
        let range = opening_range::<H>;
        assert_eq!(range(12, 12), None);
        assert_eq!(range(11, 13), None);
        assert_eq!(range(12, 13), Some(0..13 + hash));
        assert_eq!(range(12, 12 + page), Some(0..12 + page + hash));
        assert_eq!(range(12, 13 + page), Some(0..12 + page));
        assert_eq!(range(13, 13 + page), Some(13..13 + page + hash));
        assert_eq!(range(13, 14 + page), None);
        assert_eq!(range(u64::MAX - 1, u64::MAX), None);
        assert_eq!(range(12, u64::MAX - hash), Some(0..12 + page));
        for end in [13, 12 + page, 13 + page, 3 * page] {
            for pos in 0..=end + 1 {
                let Some(span) = range(pos, end) else {
                    assert!(!(12..end).contains(&pos) || pos != 12 && end - pos > page);
                    continue;
                };
                let from = span.start.max(12);
                let to = span.end.min(end);
                assert_eq!(from..to, pos..end.min(pos + page));
                assert!(span.start == 0 || span.end == end + hash);
            }
        }
    }
    check::<fori_core::Sha1>();
    check::<fori_core::Sha256>();
}

#[test]
fn measuring_the_current_span_never_loads_or_switches_windows() -> io::Result<()> {
    use fori_core::Sha1;

    let file = std::fs::File::open(std::env::current_exe()?)?;
    let mut window = Window::<Sha1> {
        pack: Some(Id::null()),
        stamp: None,
        start: 100,
        bytes: vec![1, 2, 3, 4].into(),
        previous: Some((104, vec![5, 6].into())),
        ..Window::default()
    };
    for (pos, end, expected) in [(99, 110, &[][..]), (101, 103, &[2, 3]), (102, 110, &[3, 4]), (104, 110, &[])] {
        let cursor = window.cursor(Id::null(), Region { file: &file, pos, end });
        assert_eq!(cursor.current_span(), expected);
        assert_eq!(cursor.region.pos, pos);
        assert_eq!(window.start, 100);
    }
    let mut cursor = window.cursor(Id::null(), Region { file: &file, pos: 104, end: 106 });
    assert_eq!(cursor.fill_buf()?, &[5, 6]);
    assert_eq!(cursor.current_span(), &[5, 6]);
    Ok(())
}

#[test]
fn cached_hits_respect_a_shorter_region_without_trimming_the_next_cursor() -> io::Result<()> {
    use fori_core::Sha256;
    use std::os::unix::fs::FileExt;

    let file = std::fs::File::open(std::env::current_exe()?)?;
    let mut window = Window::<Sha256>::default();
    let pack = Id::null();
    for pos in [12, 4200, 300_000] {
        window.cursor(pack, Region { file: &file, pos, end: 600_000 }).fill_buf()?;
    }
    for pos in [300_000, 4300, 300_000] {
        let mut cursor = window.cursor(pack, Region { file: &file, pos, end: pos + 1 });
        let mut expected = [0; 2];
        file.read_exact_at(&mut expected, pos)?;
        assert_eq!(cursor.fill_buf()?, &expected[..1]);
        cursor.consume(1);
        assert!(cursor.fill_buf()?.is_empty());
        let mut cursor = window.cursor(pack, Region { file: &file, pos, end: pos + 2 });
        assert_eq!(cursor.fill_buf()?, expected);
    }
    Ok(())
}

#[test]
fn small_backward_scan_keeps_the_final_page() -> io::Result<()> {
    use fori_core::Sha1;
    use std::os::unix::fs::FileExt;

    let file = std::fs::File::open(std::env::current_exe()?)?;
    let mut window = Window::<Sha1>::default();
    let end = 44060;
    let split = end - 4096;
    let mut expected = [0; 64];
    let mut actual = [0; 64];
    for pos in [end - 127, end - 300, split - 100, split - 20, 12, split, 12] {
        file.read_exact_at(&mut expected, pos)?;
        window.cursor(Id::null(), Region { file: &file, pos, end }).read_exact(&mut actual)?;
        assert_eq!(actual, expected);
    }
    assert_eq!(window.bytes.len(), split as usize);
    assert_eq!(window.previous.as_ref().map(|(start, bytes)| (*start, bytes.len())), Some((split, 4096)));
    let other = Id::from_bytes(&[1; 20]).ok_or(io::ErrorKind::InvalidData)?;
    let mut cursor = window.cursor(other, Region { file: &file, pos: split, end: split + 1 });
    assert_eq!(cursor.fill_buf()?.len(), 1);
    assert!(window.previous.is_none());
    Ok(())
}

#[test]
fn a_clipped_scan_keeps_the_short_suffix() -> io::Result<()> {
    use fori_core::Sha1;

    let file = std::fs::File::open(std::env::current_exe()?)?;
    let mut window = Window::<Sha1>::default();
    for pos in [12, 4115, 3000, 12] {
        window.cursor(Id::null(), Region { file: &file, pos, end: 5622 }).fill_buf()?;
    }
    assert_eq!((window.start, window.bytes.len()), (0, 4115));
    assert_eq!(window.previous.as_ref().map(|(start, bytes)| (*start, bytes.len())), Some((4115, 1507)));
    Ok(())
}

#[test]
fn alternating_batch_reads_keep_the_promoted_prefix() -> io::Result<()> {
    use fori_core::Sha1;
    use std::os::unix::fs::FileExt;

    let file = std::fs::File::open(std::env::current_exe()?)?;
    for end in [92800, 131072, 131073] {
        let mut window = Window::<Sha1>::default();
        let mut expected = [0; 64];
        let mut actual = [0; 64];
        // Alternate between distant objects, then cross the window boundary.
        for pos in [8192, 12422, 12, 69488, 112, 73285, 65520, 12] {
            file.read_exact_at(&mut expected, pos)?;
            window.cursor(Id::null(), Region { file: &file, pos, end }).read_exact(&mut actual)?;
            assert_eq!(actual, expected);
        }
        assert_eq!((window.start, window.bytes.len()), (0, 65536));
        let tail = window.previous.as_ref().map(|(start, bytes)| (*start, bytes.len()));
        assert_eq!(tail, (end <= 131072).then_some((65536, end as usize - 65536)));
    }
    Ok(())
}

#[test]
fn scan_windows_shrink_on_distant_probes_and_resume_in_both_directions() -> io::Result<()> {
    use fori_core::Sha1;
    use std::os::unix::fs::FileExt;

    let file = std::fs::File::open(std::env::current_exe()?)?;
    let end = file.metadata()?.len();
    let mut window = Window::<Sha1>::default();
    let mut expected = [0; 64];
    let mut actual = [0; 64];
    let mut probe = |pos, size| -> io::Result<()> {
        file.read_exact_at(&mut expected, pos)?;
        window.cursor(Id::null(), Region { file: &file, pos, end }).read_exact(&mut actual)?;
        assert_eq!(actual, expected);
        assert_eq!(window.bytes.len(), size, "probe at {pos}");
        Ok(())
    };
    probe(12, 4096)?;
    probe(4200, 65536)?;
    probe(300_000, 4096)?;
    probe(20_000, 65536)?; // Hit the retained scan; no new read.
    probe(300_000, 4096)?;
    probe(120_000, 4096)?; // Outside both spans.
    probe(300_000, 4096)?;
    probe(303_200, 65536)?;
    // A fresh descending walk need not start on the last page of the pack.
    window = Window::default();
    for pos in [200_000, 197_000, 194_000, 191_000, 150_000] {
        file.read_exact_at(&mut expected, pos)?;
        window.cursor(Id::null(), Region { file: &file, pos, end }).read_exact(&mut actual)?;
        assert_eq!(actual, expected);
    }
    assert_eq!(window.bytes.len(), 65536);
    assert!(window.start < 150_000);
    let split = window.start + 65536;
    assert_eq!(window.previous.as_ref().map(|(start, _)| *start), Some(split));
    file.read_exact_at(&mut expected, split - 20)?;
    window.cursor(Id::null(), Region { file: &file, pos: split - 20, end }).read_exact(&mut actual)?;
    assert_eq!(actual, expected);
    assert_eq!(window.start, split);
    Ok(())
}

#[test]
fn distant_probes_do_not_displace_an_active_scan() -> io::Result<()> {
    use fori_core::Sha1;
    use std::os::unix::fs::FileExt;

    let file = std::fs::File::open(std::env::current_exe()?)?;
    let end = 600_000;
    let mut window = Window::<Sha1>::default();
    let mut expected = [0; 64];
    let mut actual = [0; 64];
    for pos in [12, 4200, 300_000, 8000, 330_000, 16000, 330_000, 360_000, 20000] {
        file.read_exact_at(&mut expected, pos)?;
        window.cursor(Id::null(), Region { file: &file, pos, end }).read_exact(&mut actual)?;
        assert_eq!(actual, expected);
        if pos >= 300_000 {
            assert_eq!(window.bytes.len(), 4096);
            assert_eq!(window.previous.as_ref().map(|(start, bytes)| (*start, bytes.len())), Some((4200, 65536)));
        } else if pos > 12 {
            assert_eq!((window.start, window.bytes.len()), (4200, 65536));
        }
    }
    Ok(())
}

#[test]
fn independent_streams_advance_without_evicting_each_other() -> io::Result<()> {
    use fori_core::Sha1;
    use std::os::unix::fs::FileExt;

    let file = std::fs::File::open(std::env::current_exe()?)?;
    let end = 600_000;
    let mut window = Window::<Sha1>::default();
    let mut expected = [0; 64];
    let mut actual = [0; 64];
    for pos in [12, 4200, 300_000, 304_000, 69_800, 370_000, 80_000, 380_000] {
        file.read_exact_at(&mut expected, pos)?;
        window.cursor(Id::null(), Region { file: &file, pos, end }).read_exact(&mut actual)?;
        assert_eq!(actual, expected);
    }
    assert_eq!((window.start, window.bytes.len()), (370_000, 65536));
    assert_eq!(window.previous.as_ref().map(|(start, bytes)| (*start, bytes.len())), Some((69_800, 65536)));
    Ok(())
}

#[test]
fn nearby_disjoint_scans_do_not_reload_each_other() -> io::Result<()> {
    use fori_core::Sha1;
    use std::os::unix::fs::FileExt;

    let file = std::fs::File::open(std::env::current_exe()?)?;
    let end = 600_000;
    let left = 80_000;
    for distance in [65536 + 4096, 100_000, 2 * 65536] {
        let right = left + distance;
        let mut window = Window::<Sha1>::default();
        for pos in [left - 4096, left, right, left + 7, right + 19, left + 65_500, right] {
            let mut expected = [0; 32];
            let mut actual = [0; 32];
            file.read_exact_at(&mut expected, pos)?;
            window.cursor(Id::null(), Region { file: &file, pos, end }).read_exact(&mut actual)?;
            assert_eq!(actual, expected);
            if pos > left {
                let (active, other) = if pos >= right { (right, left) } else { (left, right) };
                assert_eq!((window.start, window.bytes.len()), (active, 65536));
                assert_eq!(window.previous.as_ref().map(|(p, b)| (*p, b.len())), Some((other, 65536)));
            }
        }
    }
    Ok(())
}

#[test]
fn displaced_edges_match_a_bytewise_oracle() {
    // Try every placement, including spans clipped a byte short, and a
    // requested offset on either side of each join.
    let wire: Vec<_> = (0..48u8).collect();
    for old in 0..=24usize {
        for used in 0..=16usize {
            for start in [0, 8, 16, 24] {
                for len in [1, 7, 16] {
                    for pos in start..start + len {
                        if (old..old + used).contains(&pos) {
                            continue;
                        }
                        let mut bytes = Span::from(wire[old..old + used].to_vec());
                        let (prefix, suffix) = overlap(&mut bytes, old as u64, start as u64, pos as u64, len);
                        let cached = |p: &usize| (old..old + used).contains(p);
                        assert_eq!(prefix, (start..pos).take_while(cached).count());
                        assert_eq!(suffix, (pos + 1..start + len).rev().take_while(cached).count());
                        assert!((prefix..len - suffix).contains(&(pos - start)));
                        let bytes = bytes.room(len);
                        bytes[prefix..len - suffix].copy_from_slice(&wire[start + prefix..start + len - suffix]);
                        assert_eq!(bytes, &wire[start..start + len]);
                    }
                }
            }
        }
    }
}

#[test]
fn short_gap_reads_do_not_move_cached_bytes_across_eof() -> io::Result<()> {
    let file = std::fs::File::open(std::env::current_exe()?)?;
    let eof = file.metadata()?.len();
    let start = eof - 4096;
    let right = start + 65536;
    let end = right + 65536;
    for prefix in [false, true] {
        for requested in [2048, 4096, 8191] {
            // Model a descriptor truncated after both slots were filled.
            let old = if prefix { start - 65536 + 1024 } else { start + 8192 };
            let mut window = Window::<fori_core::Sha1> {
                pack: Some(Id::null()),
                start: right,
                bytes: vec![0xaa; 65536].into(),
                previous: Some((old, vec![0xbb; 65536].into())),
                ..Default::default()
            };
            let pos = start + requested;
            let mut reads = super::decode_work::Refills::default();
            let mut cursor = window.cursor(Id::null(), Region { file: &file, pos, end });
            cursor.refills = Some(&mut reads);
            let mut expected = vec![0; eof.saturating_sub(pos) as usize];
            file.read_exact_at(&mut expected, pos)?;
            assert_eq!(cursor.fill_buf()?, expected);
            assert_eq!(reads.bytes, if prefix { 3072 } else { 4096 });
            if pos >= eof {
                assert_eq!(reads.calls, 2);
                assert_eq!(window.start, pos);
                assert!(window.bytes.is_empty());
            } else {
                assert_eq!(reads.calls, 1);
                assert_eq!(window.start + window.bytes.len() as u64, eof);
            }
        }
    }
    Ok(())
}

#[test]
fn failed_gap_reads_invalidate_repositioned_edges() -> io::Result<()> {
    let file = std::fs::File::open(std::env::temp_dir())?;
    for old in [20_000, 100_000] {
        let mut window = Window::<fori_core::Sha256> {
            pack: Some(Id::null()),
            start: 150_000,
            bytes: vec![0xaa; 65536].into(),
            previous: Some((old, vec![0xbb; 65536].into())),
            ..Default::default()
        };
        let mut cursor = window.cursor(Id::null(), Region { file: &file, pos: 90_000, end: 300_000 });
        assert!(cursor.fill_buf().is_err());
        assert!(window.bytes.is_empty());
        assert_eq!(window.previous.as_ref().map(|(at, b)| (*at, b.len())), Some((150_000, 65536)));
    }
    Ok(())
}

#[test]
fn descending_into_a_resident_scan_reads_only_the_gap() -> io::Result<()> {
    let file = std::fs::File::open(std::env::current_exe()?)?;
    let end = 500_000;
    let left = 80_000;
    for gap in [4096, 32_768, 65_535] {
        let right = left + 65536 + gap;
        for pos in [right - 1, left + 65536, right - gap / 2] {
            let mut window = Window::<fori_core::Sha1>::default();
            for pos in [left - 4096, left, right] {
                window.cursor(Id::null(), Region { file: &file, pos, end }).fill_buf()?;
            }
            let mut reads = super::decode_work::Refills::default();
            // Cross both joins, then check the far ends of both slots.
            for pos in [pos, (left + 65536 - 32).max(right - 65536), right - 32, right + 65536 - 64, right - 65536] {
                let mut expected = [0; 64];
                let mut actual = [0; 64];
                file.read_exact_at(&mut expected, pos)?;
                let mut cursor = window.cursor(Id::null(), Region { file: &file, pos, end });
                cursor.refills = Some(&mut reads);
                cursor.read_exact(&mut actual)?;
                assert_eq!(actual, expected);
                assert_eq!((reads.calls, reads.bytes), (1, gap));
            }
        }
    }
    Ok(())
}

#[test]
fn backward_page_probes_borrow_the_unaligned_next_page() -> io::Result<()> {
    let file = std::fs::File::open(std::env::current_exe()?)?;
    let end = 200_000;
    for split in [64, 2048, 4059, 4095] {
        let mut window = Window::<fori_core::Sha1>::default();
        window.cursor(Id::null(), Region { file: &file, pos: split, end }).fill_buf()?;
        let mut reads = super::decode_work::Refills::default();
        let mut cursor = window.cursor(Id::null(), Region { file: &file, pos: 12, end });
        cursor.refills = Some(&mut reads);
        let mut expected = [0; 4096 - 12];
        file.read_exact_at(&mut expected, 12)?;
        assert_eq!(cursor.fill_buf()?, expected);
        assert_eq!((reads.calls, reads.bytes), (1, split));
        assert_eq!(window.previous.as_ref().map(|(p, b)| (*p, b.len())), Some((split, 4096)));
    }
    Ok(())
}

#[test]
fn moving_back_to_the_pack_start_keeps_the_resident_suffix() -> io::Result<()> {
    let file = std::fs::File::open(std::env::current_exe()?)?;
    for start in [4200, 12422, 61440] {
        let mut window = Window::<fori_core::Sha256>::default();
        let end = 200_000;
        for pos in [start - 4096, start] {
            window.cursor(Id::null(), Region { file: &file, pos, end }).fill_buf()?;
        }
        let mut reads = super::decode_work::Refills::default();
        let mut cursor = window.cursor(Id::null(), Region { file: &file, pos: 12, end });
        cursor.refills = Some(&mut reads);
        let mut expected = vec![0; 65536 - 12];
        file.read_exact_at(&mut expected, 12)?;
        assert_eq!(cursor.fill_buf()?, expected);
        assert_eq!((reads.calls, reads.bytes), (1, start));
    }
    Ok(())
}

#[test]
fn advancing_into_a_resident_scan_reads_only_the_gap() -> io::Result<()> {
    use fori_core::Sha1;
    use std::os::unix::fs::FileExt;

    let file = std::fs::File::open(std::env::current_exe()?)?;
    let end = 500_000;
    let left = 80_000;
    let next = left + 65536;
    for gap in [4096, 32_768, 65_535] {
        let right = next + gap;
        for skip in [0, 4095] {
            let mut window = Window::<Sha1>::default();
            for pos in [left - 4096, left, right, left + 1, next + skip] {
                window.cursor(Id::null(), Region { file: &file, pos, end }).fill_buf()?;
            }
            assert_eq!((window.start, window.bytes.len() as u64), (next + skip, gap - skip));
            assert_eq!(window.previous.as_ref().map(|(p, b)| (*p, b.len())), Some((right, 65536)));
            // Continue a body across the join, then alternate between both ends.
            let mut reads = super::decode_work::Refills::default();
            for pos in [right - 1, right + 65536 - 64, next + skip, right + 5] {
                let mut expected = [0; 64];
                let mut actual = [0; 64];
                file.read_exact_at(&mut expected, pos)?;
                let mut cursor = window.cursor(Id::null(), Region { file: &file, pos, end });
                cursor.refills = Some(&mut reads);
                cursor.read_exact(&mut actual)?;
                assert_eq!(actual, expected);
                assert_eq!((reads.calls, reads.bytes), (0, 0));
                assert_eq!(
                    window.previous.as_ref().map(|(_, b)| window.bytes.len() + b.len()),
                    Some((65536 + gap - skip) as usize)
                );
            }
            let mut cursor = window.cursor(Id::null(), Region { file: &file, pos: right + 65535, end: right + 65544 });
            cursor.refills = Some(&mut reads);
            cursor.read_exact(&mut [0; 9])?;
            assert_eq!((reads.calls, reads.bytes), (if gap - skip > 65536 - 8 { 2 } else { 1 }, 8));
        }
    }
    Ok(())
}

#[test]
fn crossing_the_upper_scan_preserves_both_sides_of_the_join() -> io::Result<()> {
    use fori_core::Sha1;
    use std::os::unix::fs::FileExt;

    let file = std::fs::File::open(std::env::current_exe()?)?;
    let end = 500_000;
    let left = 80_000;
    let next = left + 65536;
    for gap in [4124, 32992, 63922] {
        let right = next + gap;
        let mut window = Window::<Sha1>::default();
        let mut reads = super::decode_work::Refills::default();
        for pos in [
            left - 4096,
            left,
            right,
            left + 1,
            next,
            right + 65536 - 1614,
            next + 2062,
            right + 2062,
            next,
            right + 65536 - 1614,
        ] {
            let mut expected = [0; 2062];
            let mut actual = [0; 2062];
            file.read_exact_at(&mut expected, pos)?;
            let mut cursor = window.cursor(Id::null(), Region { file: &file, pos, end });
            cursor.refills = Some(&mut reads);
            cursor.read_exact(&mut actual)?;
            assert_eq!(actual, expected);
        }
        assert_eq!((reads.calls, reads.bytes), (5, 4096 + 3 * 65536));
        assert_eq!(window.bytes.len() + window.previous.as_ref().map_or(0, |(_, b)| b.len()), 2 * 65536);
    }
    Ok(())
}

#[test]
fn a_clipped_second_span_must_cover_the_entire_planned_suffix() -> io::Result<()> {
    use fori_core::Sha256;
    use std::os::unix::fs::FileExt;

    let file = std::fs::File::open(std::env::current_exe()?)?;
    let left = 90_000;
    let next = left + 65536;
    let right = next + 16_384;
    for suffix in [1, 4096, 49_151, 49_152] {
        let clipped = right + suffix;
        for end in [clipped, clipped + 1, right + 65536] {
            let mut window = Window::<Sha256>::default();
            for pos in [left - 4096, left, right, left] {
                window.cursor(Id::null(), Region { file: &file, pos, end: clipped }).fill_buf()?;
            }
            // A single missing byte needs a normal read, unless it falls
            // beyond the requested scan. Allocation size is not coverage.
            let covered = clipped >= end.min(next + 65536);
            let mut cursor = window.cursor(Id::null(), Region { file: &file, pos: next, end });
            let expected_len = if covered { right - next } else { (end - next).min(65536) };
            assert_eq!(cursor.fill_buf()?.len() as u64, expected_len);
            let mut expected = vec![0; (end - next) as usize];
            file.read_exact_at(&mut expected, next)?;
            let mut actual = Vec::new();
            cursor.read_to_end(&mut actual)?;
            assert_eq!(actual, expected);
            assert!(cursor.fill_buf()?.is_empty());
        }
    }
    Ok(())
}

#[test]
fn disjoint_jumps_keep_distant_scans_and_plain_streams_use_one_slot() -> io::Result<()> {
    use fori_core::Sha1;

    let file = std::fs::File::open(std::env::current_exe()?)?;
    let end = 700_000;
    let mut window = Window::<Sha1>::default();
    for pos in [12, 4200, 69736, 139367] {
        window.cursor(Id::null(), Region { file: &file, pos, end }).fill_buf()?;
        // Exact continuation and a gap one byte short of a page are scans.
        assert!(window.previous.is_none());
    }
    for pos in [500_000, 504_000, 600_000] {
        window.cursor(Id::null(), Region { file: &file, pos, end }).fill_buf()?;
        assert_eq!(window.previous.as_ref().map(|(p, b)| (*p, b.len())), Some((139367, 65536)));
    }
    assert_eq!((window.start, window.bytes.len()), (600_000, 65536));
    Ok(())
}

#[test]
fn a_backward_jump_keeps_the_clipped_scan_until_the_pack_changes() -> io::Result<()> {
    use fori_core::Sha256;
    use std::os::unix::fs::FileExt;

    let file = std::fs::File::open(std::env::current_exe()?)?;
    let end = 220_000;
    let mut window = Window::<Sha256>::default();
    for pos in [175_904, 180_000, 80_000, 219_990] {
        let mut expected = [0; 10];
        file.read_exact_at(&mut expected, pos)?;
        let mut cursor = window.cursor(Id::null(), Region { file: &file, pos, end });
        assert_eq!(cursor.fill_buf()?.first_chunk(), Some(&expected));
    }
    assert_eq!((window.start, window.bytes.len()), (180_000, 40_000));
    assert_eq!(window.previous.as_ref().map(|(p, b)| (*p, b.len())), Some((80_000, 65536)));
    let pack = Id::from_bytes(&[1; 32]).ok_or(io::ErrorKind::InvalidData)?;
    let mut cursor = window.cursor(pack, Region { file: &file, pos: 80_000, end: 80_001 });
    assert_eq!(cursor.fill_buf()?.len(), 1);
    assert!(window.previous.is_none());
    Ok(())
}

#[test]
fn alternating_short_tail_and_prefix_keep_both_spans() -> io::Result<()> {
    use fori_core::Sha1;
    use std::os::unix::fs::FileExt;

    let file = std::fs::File::open(std::env::current_exe()?)?;
    let mut window = Window::<Sha1>::default();
    let end = 80 * 4096 + 317;
    for pos in [12, end - 20, 12, end - 20] {
        let mut expected = [0; 20];
        file.read_exact_at(&mut expected, pos)?;
        let mut cursor = window.cursor(Id::null(), Region { file: &file, pos, end });
        let bytes = cursor.fill_buf()?;
        assert_eq!(bytes.first_chunk(), Some(&expected));
        if pos == end - 20 {
            assert_eq!(bytes.len(), 20);
        }
    }
    assert_eq!(window.start, end - 317);
    assert_eq!(window.previous.as_ref().map(|(start, bytes)| (*start, bytes.len())), Some((0, 4096)));
    Ok(())
}

#[test]
fn random_probes_share_a_page_before_scanning() -> io::Result<()> {
    use fori_core::Sha1;
    use std::os::unix::fs::FileExt;

    let file = std::fs::File::open(std::env::current_exe()?)?;
    let end = file.metadata()?.len();
    let mut window = Window::<Sha1>::default();
    let pack = Id::null();
    for pos in [12, 50342, 38194, 37921, 50342, 38194, 50342, 37921] {
        let mut expected = [0; 64];
        let mut actual = [0; 64];
        file.read_exact_at(&mut expected, pos)?;
        window.cursor(pack, Region { file: &file, pos, end }).read_exact(&mut actual)?;
        assert_eq!(actual, expected);
        assert_eq!(window.bytes.len(), 4096);
    }
    assert_eq!(window.start, 36864);
    assert_eq!(window.previous.as_ref().map(|(start, _)| *start), Some(49152));
    let mut actual = [0; 64];
    let mut expected = [0; 64];
    file.read_exact_at(&mut expected, 40950)?;
    window.cursor(pack, Region { file: &file, pos: 40950, end }).read_exact(&mut actual)?;
    assert_eq!(actual, expected);
    assert_eq!(window.bytes.capacity(), 65536);
    for pos in [40900, 40500, 38000, 12000] {
        file.read_exact_at(&mut expected, pos)?;
        window.cursor(pack, Region { file: &file, pos, end }).read_exact(&mut actual)?;
        assert_eq!(actual, expected);
        assert_eq!(window.start, 0);
    }
    // A backwards scan starts at a clipped final page. Never return the trailer.
    let mut tail = Window::<Sha1>::default();
    let end = 100_000;
    for pos in [end - 100, end - 300, end - 4200, end - 24000] {
        file.read_exact_at(&mut expected, pos)?;
        let mut cursor = tail.cursor(pack, Region { file: &file, pos, end });
        assert!(cursor.fill_buf()?.len() as u64 <= end - pos);
        cursor.read_exact(&mut actual)?;
        assert_eq!(actual, expected);
    }
    assert_eq!(tail.start, end - 4200 - (65536 - 4096));
    Ok(())
}

impl<H: HashKind> Read for Cursor<'_, H> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = self.fill_buf()?.read(buf)?;
        self.consume(n);
        Ok(n)
    }
}

#[test]
fn many_jumps_are_served_from_blocks() -> io::Result<()> {
    use fori_core::Sha1;
    let path = std::env::current_exe()?;
    let (file, bytes) = (std::fs::File::open(&path)?, std::fs::read(path)?);
    let end = bytes.len().min(5 << 20) as u64;
    let mut window = Window::<Sha1>::default();
    let mut pos = 12;
    for _ in 0..4000 {
        pos = (pos * 7919 + 104_729) % end;
        let mut cursor = window.cursor(Id::null(), Region { file: &file, pos, end });
        let mut actual = vec![0; 200.min((end - pos) as usize)];
        cursor.read_exact(&mut actual)?;
        assert_eq!(actual, bytes[pos as usize..][..actual.len()]);
    }
    let blocks = &window.blocks;
    assert!(blocks.misses > Blocks::PATIENCE && blocks.kept.len() == blocks.order.len());
    assert!(blocks.kept.len() as u64 <= end.div_ceil(Blocks::SIZE));
    // Another image never sees the old bytes.
    window.cursor(Id::parse(&[b'1'; 40]).map_err(io::Error::other)?, Region { file: &file, pos: 12, end });
    assert!(window.blocks.kept.is_empty());
    Ok(())
}
