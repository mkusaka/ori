//! Read ahead to known header positions, rather than guessing the stream
//! direction from the last two misses. Random delta bases use their own window.
mod slot;
use slot::Slot;

use super::{Region, boundary_entry, invalid};
use fori_core::{Error, HashKind, Id, ObjectKind};
use std::cell::Cell;
use std::fs::File;
use std::io::{self, BufRead, Read};
use std::time::{Duration, Instant};

// Resolve REF names against the same pinned index before storing them.
// Keep the distinction: only OFS guarantees a physically earlier base.
#[derive(Clone, Copy)]
#[cfg_attr(test, derive(Debug, PartialEq))]
pub(super) enum Link {
    Whole(ObjectKind),
    Ofs(u64),
    Ref(u64),
}

const SPAN: usize = 65536;
const PREFIX: usize = 128;
const MAX_GAP: u64 = 16384;
const MAX_WORKERS: usize = 4;

pub(super) fn workers(rows: usize) -> usize {
    // Bound both thread startup and the temporary table of parsed headers.
    if !(8192..=65536).contains(&rows) {
        return 1;
    }
    fori_core::threads(MAX_WORKERS)
}

// Keep the row count close to equal: delta prefixes aren't known until we
// parse them. Within that bound, share the bytes between nearby headers too.
fn range_ends(offsets: &[u64], workers: usize) -> [usize; MAX_WORKERS] {
    let size = offsets.len().div_ceil(workers);
    let mut ends = std::array::from_fn(|i| ((i + 1) * size).min(offsets.len()));
    if size < 64 || workers == 1 {
        return ends;
    }
    // About two KiB of read work per header in the clocked parallel scan.
    // A gap beyond the read-ahead limit starts a new, short probe instead.
    const HEADER: u64 = 2048;
    let gap = |i: usize| offsets[i] - offsets[i - 1];
    let cost = |i| {
        let bytes = gap(i);
        HEADER + if bytes > MAX_GAP { PREFIX as u64 } else { bytes }
    };
    // The first row has no preceding gap. Give it the average weight so
    // uniform spacing still produces equal ranges.
    let tail = (1..offsets.len()).map(cost).sum::<u64>();
    let mut spent = tail / (offsets.len() - 1) as u64;
    let total = spent + tail;
    let mut row = 1;
    for (i, cut) in ends[..workers - 1].iter_mut().enumerate() {
        let goal = total * (i + 1) as u64 / workers as u64;
        while spent < goal {
            spent += cost(row);
            row += 1;
        }
        let lo = *cut - size / 8;
        let hi = *cut + size / 8;
        let split = row.clamp(lo, hi);
        // Prefer a nearby natural break so two workers don't read separate
        // prefixes in the same cluster. Break ties by proximity to the split.
        *cut = ((split - 8).max(lo)..=(split + 8).min(hi))
            .max_by_key(|&at| (gap(at).min(MAX_GAP + 1), std::cmp::Reverse(at.abs_diff(split))))
            .unwrap_or(split);
    }
    ends
}

// The prefix decoder may refill the same scan while its timer is running.
#[derive(Default)]
pub(super) struct Work {
    reads: Cell<Duration>,
    prefixes: Cell<u64>,
    compressed: Cell<u64>,
    elapsed: Cell<Duration>,
    nested: Cell<Duration>,
    total: Cell<Duration>,
    longest: Cell<Duration>,
    scope: Cell<Duration>,
}

impl Work {
    pub(super) fn start(&self) -> (Instant, Duration) {
        (Instant::now(), self.reads.get())
    }

    pub(super) fn record(&self, (start, before): (Instant, Duration), bytes: u64) {
        self.elapsed.set(self.elapsed.get() + start.elapsed());
        self.nested.set(self.nested.get() + (self.reads.get() - before));
        self.prefixes.set(self.prefixes.get() + 1);
        self.compressed.set(self.compressed.get() + bytes);
    }

    fn merge(&self, other: Self) {
        self.reads.set(self.reads.get() + other.reads.get());
        self.prefixes.set(self.prefixes.get() + other.prefixes.get());
        self.compressed.set(self.compressed.get() + other.compressed.get());
        self.elapsed.set(self.elapsed.get() + other.elapsed.get());
        self.nested.set(self.nested.get() + other.nested.get());
        self.total.set(self.total.get() + other.total.get());
        self.longest.set(self.longest.get().max(other.total.get()));
    }

    pub(super) fn emit(&self) {
        fori_core::trace::number("fetch", "range_scope_ns", self.scope.get().as_nanos());
        fori_core::trace::number("fetch", "range_sum_ns", self.total.get().as_nanos());
        fori_core::trace::number("fetch", "range_max_ns", self.longest.get().as_nanos());
        fori_core::trace::number("fetch", "ordered_read_ns", self.reads.get().as_nanos());
        fori_core::trace::number("fetch", "prefix_read_ns", self.nested.get().as_nanos());
        fori_core::trace::number("fetch", "prefix_ns", self.elapsed.get().as_nanos());
        fori_core::trace::number("fetch", "prefix_count", self.prefixes.get());
        fori_core::trace::number("fetch", "prefix_compressed", self.compressed.get());
    }
}

// Offsets are sorted and deduplicated before the scan. Leave room for the
// last header's prefix even when the next object starts in the same span.
fn span(start: u64, following: &[u64]) -> (u64, &[u64]) {
    let mut last = start;
    for (i, &next) in following.iter().enumerate() {
        if next - start > (SPAN - PREFIX) as u64 || next - last > MAX_GAP {
            return (last, &following[i..]);
        }
        last = next;
    }
    (last, &[])
}

// Two greedy reads fix the outer endpoints. Move their split only if
// skipping a larger gap saves bytes without pushing a header into a third read.
fn plan(start: u64, following: &[u64]) -> (u64, Option<u64>) {
    let (last, rest) = span(start, following);
    let Some((&next, tail)) = rest.split_first() else { return (last, None) };
    let mut widest = next - last;
    // A header inside the prefix may need no second read at all. A large
    // gap at or above the limit cannot be improved by moving the split.
    if !(PREFIX as u64..MAX_GAP).contains(&widest) {
        return (last, None);
    }
    let (end, _) = span(next, tail);
    let mut split = last;
    let first = &following[..following.len() - rest.len()];
    for (i, &right) in first.iter().enumerate().rev() {
        if end - right > (SPAN - PREFIX) as u64 {
            break;
        }
        let left = if i == 0 { start } else { first[i - 1] };
        if right - left > widest {
            widest = right - left;
            split = left;
        }
    }
    (split, Some(end))
}

// Boundary checks need only the kind of a whole object. Through byte nine
// the size uses at most 4 + 8 * 7 bits. Leave byte ten's overflow check,
// split headers and all deltas to the full parser.
fn blob_width(bytes: &[u8]) -> Option<usize> {
    if bytes.first()? & 0x70 != 0x30 {
        return None;
    }
    bytes.iter().take(super::SIZE_BYTES - 1).position(|b| b & 0x80 == 0).map(|i| i + 1)
}

pub(super) struct Scan<'a> {
    pub(super) work: Option<&'a Work>,
    region: Region<'a>,
    // Keep the consumed prefix too: an OFS base may precede this target.
    buffer: Vec<u8>,
    filled: usize,
    used: usize,
    last: u64,
    second: Option<u64>,
    #[cfg(test)]
    projected: usize,
    pub(super) calls: u64,
    pub(super) bytes: u64,
    deferred: Option<Vec<(u64, usize)>>,
    types_only: bool,
}

impl<'a> Scan<'a> {
    pub(super) fn buffered(file: &'a File, end: u64) -> Self {
        let region = Region { file, pos: 0, end };
        Self {
            work: None,
            region,
            buffer: Vec::new(),
            filled: 0,
            used: 0,
            last: 0,
            second: None,
            #[cfg(test)]
            projected: 0,
            calls: 0,
            bytes: 0,
            deferred: None,
            types_only: false,
        }
    }

    pub(super) fn parallel<H: HashKind>(
        &mut self,
        offsets: &[u64],
        workers: usize,
        lookup: impl Fn(&Id<H>) -> fori_core::Result<u64> + Sync,
    ) -> fori_core::Result<Vec<Slot>> {
        let file = self.region.file;
        let end = self.region.end;
        let origin = self.work.map(|_| Instant::now());
        let types_only = self.types_only;
        let mut intervals = Vec::new();
        let run = |(positions, entries): (&[u64], &mut [Slot])| {
            let timing = origin.map(|clock| (clock, clock.elapsed(), Work::default()));
            let mut scan = Scan::buffered(file, end);
            scan.work = timing.as_ref().map(|(_, _, work)| work);
            scan.types_only = types_only;
            scan.deferred = super::trace_ranges().then(Vec::new);
            let mut state = None;
            for (row, (&pos, entry)) in positions.iter().zip(entries).enumerate() {
                if !(12..end).contains(&pos) {
                    return Err(invalid());
                }
                *entry = scan.requested(pos, &positions[row + 1..], &mut state, &lookup)?.into();
            }
            let Scan { calls, bytes, deferred, .. } = scan;
            let interval = timing.map(|(clock, start, work)| {
                let stop = clock.elapsed();
                work.total.set(stop.saturating_sub(start));
                (start, stop, work)
            });
            Ok((calls, bytes, deferred, interval))
        };
        if offsets.is_empty() || !(1..=MAX_WORKERS).contains(&workers) {
            return Err(invalid());
        }
        let ends = range_ends(offsets, workers);
        let mut entries = vec![Slot::Whole(ObjectKind::Tree); offsets.len()];
        std::thread::scope(|scope| -> fori_core::Result<()> {
            let (local, mut remaining) = entries.split_at_mut(ends[0]);
            let first = (&offsets[..ends[0]], local);
            let mut handles = Vec::with_capacity(workers - 1);
            for pair in ends[..workers].windows(2) {
                let positions = &offsets[pair[0]..pair[1]];
                if positions.is_empty() {
                    break;
                }
                let (output, rest) = remaining.split_at_mut(positions.len());
                remaining = rest;
                let chunk = (positions, output);
                handles.push(
                    std::thread::Builder::new()
                        .spawn_scoped(scope, move || run(chunk))
                        .map_err(|e| Error::io("start boundary scan", "pack", e))?,
                );
            }
            let local = run(first);
            let joined = handles.into_iter().map(|h| h.join().unwrap_or_else(|_| Err(invalid())));
            for result in std::iter::once(local).chain(joined) {
                let (calls, bytes, ranges, work) = result?;
                self.calls += calls;
                self.bytes += bytes;
                if let (Some(total), Some((start, stop, part))) = (self.work, work) {
                    intervals.push((start, stop, bytes, part.prefixes.get()));
                    total.merge(part);
                }
                // Only the main thread owns the enclosing Trace2 region.
                for (start, n) in ranges.into_iter().flatten() {
                    fori_core::trace::number("odb", "pack_ordered", format_args!("{start} {n}"));
                }
            }
            Ok(())
        })?;
        if let (Some(work), Some(origin)) = (self.work, origin) {
            work.scope.set(origin.elapsed());
            // Trace output must not delay a still-running range.
            for (start, stop, bytes, prefixes) in intervals {
                fori_core::trace::number("fetch", "range_start_ns", start.as_nanos());
                fori_core::trace::number("fetch", "range_stop_ns", stop.as_nanos());
                fori_core::trace::number("fetch", "range_bytes", bytes);
                fori_core::trace::number("fetch", "range_prefixes", prefixes);
            }
        }
        Ok(entries)
    }

    pub(super) fn buffered_at(&self, pos: u64) -> &[u8] {
        let start = self.region.pos - self.filled as u64;
        let skip = pos.wrapping_sub(start);
        if skip < self.filled as u64 { &self.buffer[skip as usize..self.filled] } else { &[] }
    }

    pub(super) fn requested<H: HashKind>(
        &mut self,
        pos: u64,
        following: &[u64],
        state: &mut Option<zlib_rs::Inflate>,
        lookup: impl FnOnce(&Id<H>) -> fori_core::Result<u64>,
    ) -> fori_core::Result<Link> {
        self.position(pos, following);
        // Inspect only returned bytes, never the unused capacity after a short read.
        if let Some(width) = blob_width(&self.buffer[self.used..self.filled]) {
            self.used += width;
            #[cfg(test)]
            {
                self.projected += 1;
            }
            return Ok(Link::Whole(ObjectKind::Blob));
        }
        let work = self.work;
        let delta_size = !self.types_only;
        boundary_entry(self, pos, delta_size, state, work, lookup)
    }

    fn position(&mut self, pos: u64, following: &[u64]) {
        let available = self.buffered_at(pos).len();
        if available != 0 {
            self.used = self.filled - available;
            return;
        }
        self.used = 0;
        self.filled = 0;
        self.region.pos = pos;
        // Keep both endpoints across short reads. A long delta prefix may
        // already have brought some or all of the second span into the buffer.
        if pos > self.last {
            if let Some(end) = self.second.take().filter(|&end| pos <= end) {
                self.last = end;
            } else {
                (self.last, self.second) = plan(pos, following);
            }
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Reach {
    Blob,
    Body(ObjectKind),
    Base(ObjectKind),
}

impl Reach {
    pub(super) fn kind(self) -> ObjectKind {
        match self {
            Self::Blob => ObjectKind::Blob,
            Self::Body(kind) | Self::Base(kind) => kind,
        }
    }
}

/// Resolve stored types and identify linked bodies that will serve as delta bases.
pub(super) fn reachability<H: HashKind>(
    file: &File,
    end: u64,
    offsets: &[u64],
    lookup: impl Fn(&Id<H>) -> fori_core::Result<u64> + Sync,
) -> fori_core::Result<Vec<Reach>> {
    let mut scan = Scan::buffered(file, end);
    scan.types_only = true;
    let rows = scan.parallel(offsets, workers(offsets.len()), lookup)?;
    resolved_roles(offsets, &rows)
}

fn resolved_roles(offsets: &[u64], rows: &[Slot]) -> fori_core::Result<Vec<Reach>> {
    #[derive(Clone, Copy)]
    enum State {
        Unseen,
        Pending,
        Known(ObjectKind),
    }
    let mut kinds = vec![State::Unseen; rows.len()];
    let mut bases = vec![false; rows.len()];
    let mut path = Vec::new();
    for start in 0..rows.len() {
        let mut row = start;
        let kind = loop {
            match kinds[row] {
                State::Unseen => (),
                State::Pending => return Err(invalid()),
                State::Known(kind) => break kind,
            }
            kinds[row] = State::Pending;
            path.push(row);
            match rows[row].link().continue_value().ok_or_else(invalid)? {
                Link::Whole(kind) => break kind,
                Link::Ofs(base) | Link::Ref(base) => {
                    row = offsets.binary_search(&base).map_err(|_| invalid())?;
                    bases[row] = true;
                }
            }
        };
        for row in path.drain(..) {
            kinds[row] = State::Known(kind);
        }
    }
    kinds
        .into_iter()
        .zip(bases)
        .map(|(state, base)| match state {
            State::Known(ObjectKind::Blob) => Ok(Reach::Blob),
            State::Known(kind) if base => Ok(Reach::Base(kind)),
            State::Known(kind) => Ok(Reach::Body(kind)),
            _ => Err(invalid()),
        })
        .collect()
}

#[test]
fn blob_kinds_follow_forward_chains_but_refuse_cycles_and_missing_bases() {
    let offsets = [12, 20, 30, 40];
    let mut rows =
        [Link::Ref(40), Link::Whole(ObjectKind::Tree), Link::Ofs(20), Link::Whole(ObjectKind::Blob)].map(Slot::from);
    assert_eq!(
        resolved_roles(&offsets, &rows).ok(),
        Some(vec![Reach::Blob, Reach::Base(ObjectKind::Tree), Reach::Body(ObjectKind::Tree), Reach::Blob,])
    );
    rows[3] = Link::Ofs(12).into();
    assert!(resolved_roles(&offsets, &rows).is_err());
    rows[3] = Link::Ofs(31).into();
    assert!(resolved_roles(&offsets, &rows).is_err());
}

impl Read for Scan<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        let n = self.fill_buf()?.read(buf)?;
        self.consume(n);
        Ok(n)
    }
}

impl BufRead for Scan<'_> {
    fn fill_buf(&mut self) -> io::Result<&[u8]> {
        if self.used == self.filled && self.region.pos < self.region.end {
            // PREFIX is a read-ahead allowance, not a limit on compressed input.
            let start = self.region.pos;
            let limit = if start <= self.last { (self.last - start) as usize + PREFIX } else { 4096 };
            // The coordinator only accounts for worker reads; it never fills.
            if self.buffer.is_empty() {
                self.buffer.resize(SPAN, 0);
            }
            let clock = self.work.map(|_| Instant::now());
            let n = self.region.read(&mut self.buffer[..limit.min(SPAN)])?;
            if let (Some(work), Some(clock)) = (self.work, clock) {
                work.reads.set(work.reads.get() + clock.elapsed());
            }
            self.used = 0;
            self.filled = n;
            if let Some(ranges) = &mut self.deferred {
                ranges.push((start, n));
            } else if super::trace_ranges() {
                fori_core::trace::number("odb", "pack_ordered", format_args!("{start} {n}"));
            }
            self.calls += 1;
            self.bytes += n as u64;
        }
        Ok(&self.buffer[self.used..self.filled])
    }

    fn consume(&mut self, n: usize) {
        self.used += n.min(self.filled - self.used);
    }
}

const NEAR: usize = 8;

// OFS always points backwards. Pack writers often put a delta immediately
// after its base, or after a few siblings sharing that base.
pub(super) fn prior_row(prior: &[u64], base: u64) -> Option<usize> {
    let (&last, rest) = prior.split_last()?;
    if base >= last {
        return (base == last).then_some(rest.len());
    }
    let split = prior.len().saturating_sub(NEAR);
    let (older, near) = rest.split_at(split);
    if split != 0 && base < near[0] {
        older.binary_search(&base).ok()
    } else {
        near.binary_search(&base).ok().map(|i| i + split)
    }
}

// Only the separate range probe records where first-time parses came from.
#[derive(Default)]
pub(super) struct Sources {
    bases: usize,
    backward: usize,
    forward: usize,
    split: usize,
    ofs: usize,
    refs: usize,
    prefixes: usize,
    adjacent: usize,
    near: usize,
    far: usize,
    missing: usize,
}

impl Sources {
    pub(super) fn prior(&mut self, row: usize, base: Option<usize>) {
        match base.map(|i| row - i) {
            Some(1) => self.adjacent += 1,
            Some(2..=NEAR) => self.near += 1,
            Some(_) => self.far += 1,
            None => self.missing += 1,
        }
    }

    pub(super) fn base(&mut self, pos: u64, start: u64, next: u64, consumed: u64) {
        self.bases += 1;
        if next > pos {
            if consumed > next {
                self.split += 1;
            } else if pos < start {
                self.backward += 1;
            } else {
                self.forward += 1;
            }
        }
    }

    pub(super) fn record(&mut self, entry: &Link, requested: bool) {
        match entry {
            Link::Ofs(_) => self.ofs += 1,
            Link::Ref(_) => self.refs += 1,
            Link::Whole(_) => return,
        }
        self.prefixes += usize::from(requested);
    }

    pub(super) fn emit(&self, targets: usize) {
        for (key, n) in [
            ("scan_targets", targets),
            ("scan_bases", self.bases),
            ("scan_backward", self.backward),
            ("scan_forward", self.forward),
            ("scan_split", self.split),
            ("scan_ofs", self.ofs),
            ("scan_ref", self.refs),
            ("scan_prefixes", self.prefixes),
            ("scan_ofs_adjacent", self.adjacent),
            ("scan_ofs_near", self.near),
            ("scan_ofs_far", self.far),
            ("scan_ofs_missing", self.missing),
        ] {
            fori_core::trace::number("odb", key, n);
        }
    }
}

#[cfg(test)]
mod blobs;
#[cfg(test)]
mod ranges;

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::FileExt;

    #[test]
    fn prefix_work_counts_only_requested_input_and_nested_refills() -> Result<(), Box<dyn std::error::Error>> {
        use fori_core::{FileMode, Sha1, TempFile};
        use std::io::Write;

        let mut file = TempFile::new(&std::env::temp_dir(), FileMode::Private)?;
        let mut data = vec![0; 24];
        data[12] = 0x30;
        data[13] = 0x30;
        // OFS, then empty stored blocks spanning the initial read and a continuation.
        data.extend_from_slice(b"\x64\x0c\x78\x01");
        data.extend_from_slice(&[0, 0, 0, 255, 255].repeat(900));
        data.extend_from_slice(b"\x01\x04\0\xfb\xff\x01\x01\x01b\0\x6f\0\x66");
        let end = data.len() as u64;
        data.extend_from_slice(&[0; 64]);
        file.write_all(&data)?;
        let reader = File::open(file.path())?;
        let work = Work::default();
        let mut state = None;
        for requested in [false, true, true] {
            let mut scan = Scan::buffered(&reader, data.len() as u64);
            scan.work = Some(&work);
            scan.position(24, &[]);
            let before = work.reads.get();
            scan.fill_buf()?;
            let initial = work.reads.get() - before;
            let nested = work.nested.get();
            let compressed = work.compressed.get();
            boundary_entry::<Sha1>(&mut scan, 24, requested, &mut state, Some(&work), |_| Err(invalid()))?;
            assert_eq!(scan.calls, if requested { 3 } else { 1 });
            assert_eq!(work.nested.get() - nested, work.reads.get() - before - initial);
            let consumed = scan.region.pos - (scan.filled - scan.used) as u64;
            assert_eq!(work.compressed.get() - compressed, consumed - 26);
            assert!(consumed <= end);
        }
        assert_eq!(work.prefixes.get(), 2);
        assert!(work.elapsed.get() >= work.nested.get());

        let parallel = Work::default();
        let mut scan = Scan::buffered(&reader, end);
        scan.work = Some(&parallel);
        let entries = scan.parallel::<Sha1>(&[12, 13, 24], 2, |_| Err(invalid()))?;
        let stride = std::mem::size_of_val(entries.as_slice()) / entries.len();
        eprintln!("parallel slot {stride} bytes, 13437 rows: {} bytes", stride * 13437);
        assert!(stride <= 9);
        let links: Vec<_> = entries.into_iter().map(Slot::unvisited).collect();
        assert_eq!(links, [Link::Whole(ObjectKind::Blob), Link::Whole(ObjectKind::Blob), Link::Ofs(12)]);
        assert_eq!(scan.buffer.capacity(), 0);
        assert_eq!(scan.calls, 4);
        assert_eq!(scan.bytes, 129 + end - 24);
        assert_eq!(parallel.prefixes.get(), 1);
        assert_eq!(parallel.compressed.get() * 2, work.compressed.get());
        assert!(parallel.nested.get() <= parallel.reads.get().min(parallel.elapsed.get()));
        assert!(parallel.total.get() >= parallel.reads.get() + parallel.elapsed.get() - parallel.nested.get());
        assert!(parallel.total.get() <= parallel.longest.get() * 2);
        assert!(parallel.longest.get() <= parallel.scope.get());
        Ok(())
    }

    #[test]
    fn compact_links_resolve_only_validated_ref_prefixes() -> Result<(), Box<dyn std::error::Error>> {
        use fori_core::{Sha1, Sha256};
        use std::mem::size_of;
        fn check<H: HashKind>() -> Result<(), Box<dyn std::error::Error>> {
            let old = size_of::<super::super::Entry<H>>();
            let new = size_of::<Link>();
            eprintln!("{} requested link: {old} -> {new} bytes", H::FORMAT.name());
            assert!(new < old);
            let name = vec![0x81; H::LEN];
            let mut data = vec![0x72];
            data.extend_from_slice(&name);
            let mut state = None;
            let decode = |state: &mut _, bytes: &[u8], requested, base: Option<u64>| {
                boundary_entry::<H>(bytes, 28, requested, state, None, |id| {
                    assert_eq!(id.as_bytes(), name);
                    base.ok_or_else(invalid)
                })
            };
            let mut called = false;
            assert!(
                boundary_entry::<H>(data.as_slice(), 28, true, &mut state, None, |_| {
                    called = true;
                    Ok(12)
                })
                .is_err()
            );
            assert!(!called);
            assert_eq!(decode(&mut state, &data, false, Some(12))?, Link::Ref(12));
            data.extend_from_slice(b"\x78\x9c\x63\x64\x04\0\0\x05\0\x03");
            for base in [0, 12, 28, 29, u64::MAX] {
                assert_eq!(decode(&mut state, &data, true, Some(base))?, Link::Ref(base));
            }
            assert!(decode(&mut state, &data, true, None).is_err());
            Ok(())
        }
        check::<Sha1>()?;
        check::<Sha256>()
    }

    #[test]
    fn only_large_bounded_batches_can_start_workers() {
        for rows in [0, 8191, 65537, usize::MAX] {
            assert_eq!(workers(rows), 1);
        }
        for rows in [8192, 13437, 65536] {
            assert!((1..=4).contains(&workers(rows)));
        }
    }

    #[test]
    fn prior_rows_match_full_search_for_every_backward_offset() {
        let offsets: Vec<u64> = (0..130).map(|i| 12 + i * 7 + i % 5).collect();
        for (row, &pos) in offsets.iter().enumerate() {
            for base in 12..pos {
                assert_eq!(prior_row(&offsets[..row], base), offsets.binary_search(&base).ok());
            }
        }
        let high = [12, u64::MAX - 3, u64::MAX - 1];
        assert_eq!(prior_row(&high, u64::MAX - 3), Some(1));
        assert_eq!(prior_row(&high, u64::MAX - 2), None);
    }

    #[test]
    fn sparse_clusters_stop_after_the_last_header() -> io::Result<()> {
        let file = File::open(std::env::current_exe()?)?;
        let mut scan = Scan::buffered(&file, 600_000);
        let positions = [12, 4200, 4250, 75_000, 75_064, 180_000, 300_000];
        for (i, &pos) in positions.iter().enumerate() {
            Scan::position(&mut scan, pos, &positions[i + 1..]);
            let mut expected = [0; 42];
            file.read_exact_at(&mut expected, pos)?;
            let mut actual = [0; 42];
            scan.read_exact(&mut actual)?;
            assert_eq!(actual, expected);
        }
        assert_eq!(scan.calls, 4);
        assert_eq!(scan.bytes, 4250 - 12 + 64 + 4 * PREFIX as u64);
        Ok(())
    }

    #[test]
    fn dense_scan_crosses_the_span_and_stops_at_the_pinned_end() -> io::Result<()> {
        let file = File::open(std::env::current_exe()?)?;
        let positions = (12..150_000).step_by(1024).collect::<Vec<_>>();
        let end = positions.last().copied().expect("positions") + 7;
        let mut scan = Scan::buffered(&file, end);
        for (i, &pos) in positions.iter().enumerate() {
            Scan::position(&mut scan, pos, &positions[i + 1..]);
            let mut expected = [0; 7];
            file.read_exact_at(&mut expected, pos)?;
            let mut actual = [0; 7];
            scan.read_exact(&mut actual)?;
            assert_eq!(actual, expected);
        }
        assert_eq!(scan.calls, 3);
        assert!(scan.bytes <= end - 12);
        assert!(scan.fill_buf()?.is_empty());
        Ok(())
    }

    #[test]
    fn bases_borrow_only_returned_bytes_and_continue_at_their_end() -> io::Result<()> {
        use super::super::window::Window;
        use fori_core::{Id, Sha1};

        let file = File::open(std::env::current_exe()?)?;
        let end = 10_000;
        let mut scan = Scan::buffered(&file, end);
        Scan::position(&mut scan, 500, &[]);
        scan.read_exact(&mut [0; 20])?;
        let mut bases = Window::<Sha1>::default();
        for (pos, available) in [(520, 108), (627, 1), (628, 0), (519, 109), (500, 128), (499, 0), (0, 0), (9000, 0)] {
            let prefix = Scan::buffered_at(&scan, pos);
            assert_eq!(prefix.len(), available);
            let mut expected = [0; 40];
            file.read_exact_at(&mut expected, pos)?;
            let mut actual = [0; 40];
            let tail = bases.cursor(Id::null(), Region { file: &file, pos: pos + prefix.len() as u64, end });
            prefix.chain(tail).read_exact(&mut actual)?;
            assert_eq!(actual, expected);
        }
        assert_eq!(scan.fill_buf()?.len(), 108);
        assert_eq!(scan.calls, 1);
        Ok(())
    }

    #[test]
    fn backward_bases_survive_consumption_but_not_replacement() -> io::Result<()> {
        let file = File::open(std::env::current_exe()?)?;
        let mut scan = Scan::buffered(&file, 75_010);
        scan.position(12, &[700, 1000, 75_000]);
        scan.read_exact(&mut [0; 2])?;
        scan.position(1000, &[75_000]);
        scan.read_exact(&mut [0; PREFIX])?;
        assert_eq!(scan.used, scan.filled);
        let mut expected = [0; 42];
        file.read_exact_at(&mut expected, 700)?;
        assert_eq!(scan.buffered_at(700).get(..42), Some(expected.as_slice()));
        assert_eq!(scan.calls, 1);
        scan.position(75_000, &[]);
        assert!(scan.buffered_at(700).is_empty());
        assert!(scan.buffered_at(75_000).is_empty());
        scan.read_exact(&mut [0; 10])?;
        assert_eq!(scan.buffered_at(75_000).len(), 10);
        assert!(scan.buffered_at(75_010).is_empty());
        assert!(scan.buffered_at(700).is_empty());
        assert!(scan.fill_buf()?.is_empty());
        assert_eq!(scan.calls, 2);
        Ok(())
    }

    #[test]
    fn continuation_and_reposition_do_not_splice_bytes() -> io::Result<()> {
        let file = File::open(std::env::current_exe()?)?;
        let mut scan = Scan::buffered(&file, 90_000);
        let mut actual = [0; 4300];
        for pos in [500, 501, 6000] {
            Scan::position(&mut scan, pos, &[]);
            let mut expected = [0; 4300];
            file.read_exact_at(&mut expected, pos)?;
            scan.read_exact(&mut actual)?;
            assert_eq!(actual, expected);
        }
        Ok(())
    }
}
