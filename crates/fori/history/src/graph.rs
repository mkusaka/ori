//! Immutable graph layers. Parent indices are global, chunk offsets local.
use std::fs;
use std::ops::Range;
use std::path::Path;

use fori_core::{Format, HashKind, Id};

mod bloom;
mod bounds;
mod dates;
mod pages;
mod parents;
mod search;
#[cfg(test)]
mod search_tests;
mod write;

// The chain names a file, not just a checksum. Case can distinguish two layers.
fn layer_name<H: HashKind>(line: &[u8]) -> Option<(Id<H>, String)> {
    let id = Id::from_hex(line)?;
    let mut name = String::with_capacity(12 + line.len());
    name.push_str("graph-");
    name.push_str(std::str::from_utf8(line).ok()?);
    name.push_str(".graph");
    Some((id, name))
}
pub(crate) use bloom::BloomPath;
pub use bloom::Filter;
use parents::{HIGH, NONE};
pub use write::{BloomWrite, GraphCheck, GraphImage};

#[cfg(test)]
thread_local! {
    static EDGE_WORDS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

fn word(bytes: &[u8], index: usize) -> Option<u32> {
    Some(u32::from_be_bytes(*bytes.get(index.checked_mul(4)?..)?.first_chunk()?))
}

fn wide(bytes: &[u8], index: usize) -> Option<u64> {
    Some(u64::from_be_bytes(*bytes.get(index.checked_mul(8)?..)?.first_chunk()?))
}

#[derive(Default)]
struct Chunks {
    fanout: Range<usize>,
    ids: Range<usize>,
    data: Range<usize>,
    extra: Range<usize>,
    dates: Range<usize>,
    overflow: Range<usize>,
    index: Range<usize>,
    filters: Range<usize>,
    base: Range<usize>,
}

impl Chunks {
    fn parse(bytes: &[u8], count: u8, len: usize) -> Option<Self> {
        let mut out = Self::default();
        let read = |data: &[u8]| wide(data, 0);
        let table = bounds::table(bytes, count, len, read)?;
        for pair in table.windows(24).step_by(12) {
            let field = match pair.get(..4)? {
                b"OIDF" => &mut out.fanout,
                b"OIDL" => &mut out.ids,
                b"CDAT" => &mut out.data,
                b"EDGE" => &mut out.extra,
                b"GDA2" => &mut out.dates,
                b"GDO2" => &mut out.overflow,
                b"BIDX" => &mut out.index,
                b"BDAT" => &mut out.filters,
                b"BASE" => &mut out.base,
                b"\0\0\0\0" => return None,
                _ => continue,
            };
            if field.start != 0 {
                return None;
            }
            *field = bounds::span(pair, read)?;
        }
        Some(out)
    }
}

// Keep the size check and the read on the same descriptor. Growth after
// the stat must not make a bounded chain probe allocate without limit.
fn read_chain(file: impl std::io::Read, len: u64) -> Option<Vec<u8>> {
    use std::io::Read;
    const MAX: u64 = 256 * 66;
    if len > MAX {
        return None;
    }
    let mut bytes = Vec::with_capacity(len as usize + 1);
    file.take(MAX + 1).read_to_end(&mut bytes).ok()?;
    (bytes.len() <= MAX as usize).then_some(bytes)
}

#[test]
fn chain_read_checks_the_observed_size_and_the_actual_input() {
    let limit = 256 * 66;
    let bytes = vec![b'a'; limit + 17];
    for observed in [0, 41, limit as u64] {
        assert_eq!(read_chain(&bytes[..limit], observed).as_deref(), Some(&bytes[..limit]));
        let mut growing = bytes.as_slice();
        assert!(read_chain(&mut growing, observed).is_none());
        assert_eq!(growing.len(), 16);
    }
    let mut oversized = bytes.as_slice();
    assert!(read_chain(&mut oversized, u64::MAX).is_none());
    assert_eq!(oversized, bytes);
}

enum Image {
    Full(Vec<u8>),
    Paged(pages::Pages),
}

impl Image {
    fn len(&self) -> usize {
        match self {
            Self::Full(bytes) => bytes.len(),
            Self::Paged(pages) => pages.len(),
        }
    }
    fn get(&self, range: Range<usize>) -> Option<&[u8]> {
        #[cfg(test)]
        search_tests::GETS.set(search_tests::GETS.get() + 1);
        match self {
            Self::Full(bytes) => bytes.get(range),
            Self::Paged(pages) => pages.get(range),
        }
    }
    // Only combine rows whose starts use the same page. Overlap bytes
    // belong to a crossing record, not to a new row on the next page.
    fn rows(&self, chunk: &Range<usize>, rows: Range<usize>, width: usize) -> Option<&[u8]> {
        self.get(bounds::window(chunk, rows, width, matches!(self, Self::Paged(_)))?)
    }

    fn row(&self, chunk: &Range<usize>, index: usize, width: usize) -> Option<&[u8]> {
        self.get(bounds::row(chunk, index, width)?)
    }
}

struct Layer<H: HashKind> {
    bytes: Image,
    chunks: Chunks,
    checksum: Id<H>,
    start: usize,
    end: usize,
    warn: fn(&str),
    bad_edges: std::sync::Once,
    path: std::path::PathBuf,
    incompatible_bloom: bool,
}

pub(crate) struct Entry<'a, H: HashKind> {
    pub tree: Id<H>,
    pub time: u64,
    pub generation: u64,
    pub position: usize,
    first: u32,
    second: u32,
    extra: &'a [u8],
}

impl<H: HashKind> Entry<'_, H> {
    fn parents(&self) -> impl Iterator<Item = usize> + '_ {
        let direct = [self.first, self.second].into_iter().filter(|&p| p < NONE);
        // entry() ends this slice at the first marked word.
        let extra = self.extra.as_chunks::<4>().0.iter().map(|b| parents::position(u32::from_be_bytes(*b)));
        direct.chain(extra).map(|p| p as usize)
    }

    fn has_invalid_parent(&self, layer: &Layer<H>, local: usize) -> bool {
        self.parents().any(|p| parents::invalid(p, layer.start, local, layer.end))
    }
}

impl<H: HashKind> Layer<H> {
    fn parse(bytes: Vec<u8>, bases: &[Self]) -> Option<Self> {
        Self::load(Image::Full(bytes), bases)
    }

    fn load(bytes: Image, bases: &[Self]) -> Option<Self> {
        Self::load_reporting(bytes, bases, |_| {}, Default::default())
    }

    fn load_reporting(bytes: Image, bases: &[Self], warn: fn(&str), path: std::path::PathBuf) -> Option<Self> {
        let len = bytes.len().checked_sub(H::LEN)?;
        let [a, b, c, d, version, hash, count, depth] = *bytes.get(0..8)?.first_chunk()?;
        let signature = u32::from_be_bytes([a, b, c, d]);
        let expected = u32::from_be_bytes(*b"CGPH");
        if signature != expected {
            warn(&format!("error: commit-graph signature {signature:X} does not match signature {expected:X}"));
            return None;
        }
        if version != 1 {
            warn(&format!("error: commit-graph version {version:X} does not match version 1"));
            return None;
        }
        let expected = match H::FORMAT {
            Format::Sha1 => 1,
            Format::Sha256 => 2,
        };
        if hash != expected {
            warn(&format!("error: commit-graph hash version {hash:X} does not match version {expected}"));
            return None;
        }
        if usize::from(depth) != bases.len() {
            return None;
        }
        let mut chunks = Chunks::parse(bytes.get(0..bounds::start(count))?, count, len)?;
        let checksum = Id::from_bytes(bytes.get(len..bytes.len())?)?;
        let required = bases.len().checked_mul(H::LEN)?;
        if chunks.base.len() < required {
            warn(if chunks.base.start == 0 {
                "warning: commit-graph has no base graphs chunk"
            } else {
                "warning: commit-graph base graphs chunk is too small"
            });
            warn("warning: unable to find all commit-graph files");
            return None;
        }
        if chunks.base.len() > required {
            return None;
        }
        for (index, layer) in bases.iter().enumerate() {
            if bytes.row(&chunks.base, index, H::LEN)? != layer.checksum.as_bytes() {
                return None;
            }
        }
        let fanout = bytes.get(chunks.fanout.clone())?;
        if fanout.len() != 1024 || !fanout.as_chunks::<4>().0.is_sorted() {
            warn(if fanout.len() != 1024 {
                "error: commit-graph oid fanout chunk is wrong size"
            } else {
                "error: commit-graph fanout values out of order"
            });
            warn("error: commit-graph required OID fanout chunk missing or corrupted");
            return None;
        }
        let n = word(fanout, 255)? as usize;
        if chunks.ids.len() != n.checked_mul(H::LEN)? {
            warn("error: commit-graph OID lookup chunk is the wrong size");
            warn("error: commit-graph required OID lookup chunk missing or corrupted");
            return None;
        }
        if chunks.data.len() != n.checked_mul(H::LEN + 16)? {
            warn("error: commit-graph commit data chunk is wrong size");
            warn("error: commit-graph required commit data chunk missing or corrupted");
            return None;
        }
        if chunks.dates.start != 0 && chunks.dates.len() != n.checked_mul(4)? {
            warn("error: commit-graph generations chunk is wrong size");
            return None;
        }
        if n == 0 {
            return None;
        }
        let start = bases.last().map_or(0, |b| b.end);
        let end = start.checked_add(n)?;
        if end > NONE as usize {
            return None;
        }
        // Bad optional Bloom chunks do not invalidate commit ancestry, but
        // must never suppress the real tree comparison for a changed path.
        if chunks.index.start != 0 && chunks.index.len() / 4 != n {
            warn("warning: commit-graph changed-path index chunk is too small");
            chunks.index = 0..0;
        }
        if chunks.filters.start != 0 && chunks.filters.len() < 12 {
            warn(&format!(
                "warning: ignoring too-small changed-path chunk ({} < 12) in commit-graph file",
                chunks.filters.len()
            ));
            chunks.filters = 0..0;
        }
        let layer = Self {
            bytes,
            chunks,
            checksum,
            start,
            end,
            warn,
            path,
            incompatible_bloom: false,
            bad_edges: std::sync::Once::new(),
        };
        if matches!(layer.bytes, Image::Full(_)) {
            layer.validate()?;
        }
        Some(layer)
    }

    fn chunk(&self, range: &Range<usize>) -> Option<&[u8]> {
        self.bytes.get(range.clone())
    }

    fn validate(&self) -> Option<()> {
        let fanout = self.chunk(&self.chunks.fanout)?;
        let mut previous = None;
        let mut cursor = 0;
        let mut extra_cursor = 0usize;
        for bucket in 0..256 {
            let end = word(fanout, bucket)? as usize;
            if !search::valid(cursor, end, self.end.checked_sub(self.start)?) {
                return None;
            }
            for i in cursor..end {
                let id = self.id(i)?;
                if !search::accept(previous, id, bucket, <[u8]>::cmp) {
                    return None;
                }
                previous = Some(id);
                let entry = self.entry(i, !self.chunks.dates.is_empty())?;
                if !parents::header(entry.first, entry.second) {
                    return None;
                }
                extra_cursor = parents::advance(extra_cursor, entry.second, entry.extra.len())?;
                if entry.has_invalid_parent(self, i) {
                    return None;
                }
            }
            cursor = end;
        }
        parents::complete(extra_cursor, self.chunks.extra.len()).then_some(())
    }

    fn id(&self, local: usize) -> Option<&[u8]> {
        self.bytes.row(&self.chunks.ids, local, H::LEN)
    }

    fn locate(&self, id: Id<H>) -> Option<usize> {
        let byte = *id.as_bytes().first()?;
        let fanout = self.chunk(&self.chunks.fanout)?;
        let (low, high) = search::bucket(byte, |i| word(fanout, i))?;
        search::locate(
            low,
            high,
            H::LEN,
            |a, b| self.bytes.rows(&self.chunks.ids, a..b, H::LEN),
            |mid| self.id(mid),
            |candidate| candidate.cmp(id.as_bytes()),
        )
    }

    fn corrected_date(&self, local: usize, time: u64) -> Option<u64> {
        let c = &self.chunks;
        let offset = word(self.bytes.row(&c.dates, local, 4)?, 0)?;
        dates::corrected(time, offset, |i| wide(self.bytes.row(&c.overflow, i, 8)?, 0))
    }

    fn dates(&self, local: usize, data: &[u8], corrected: bool) -> Option<(u64, u64)> {
        let packed = wide(data, 1)?;
        let time = dates::time(packed);
        let generation = if corrected { self.corrected_date(local, time)? } else { dates::level(packed) };
        Some((time, generation))
    }

    fn extra_parents(&self, index: usize) -> Option<&[u8]> {
        let (range, complete) = parents::view(&self.chunks.extra, index, matches!(self.bytes, Image::Paged(_)))?;
        if !range.is_empty() {
            let edges = self.bytes.get(range)?;
            if let Some(len) = parents::list(edges.as_chunks::<4>().0) {
                return edges.get(..len);
            }
        }
        // Exhausting the pinned page before the chunk is a fallback, not corruption.
        if complete {
            self.bad_edges.call_once(|| (self.warn)("error: commit-graph extra-edges pointer out of bounds"));
        }
        None
    }

    fn entry(&self, local: usize, corrected: bool) -> Option<Entry<'_, H>> {
        let c = &self.chunks;
        let data = self.bytes.row(&c.data, local, H::LEN + 16)?;
        let (tree, data) = data.split_at_checked(H::LEN)?;
        let (time, generation) = self.dates(local, data, corrected)?;
        let second = word(data, 1)?;
        let extra = if second >= HIGH { self.extra_parents(parents::position(second) as usize)? } else { &[] };
        let entry = Entry {
            tree: Id::from_bytes(tree)?,
            time,
            generation,
            position: self.start.checked_add(local)?,
            first: word(data, 0)?,
            second,
            extra,
        };
        if matches!(self.bytes, Image::Paged(_))
            && (!parents::header(entry.first, second) || entry.has_invalid_parent(self, local))
        {
            return None;
        }
        Some(entry)
    }
}

pub struct Graph<H: HashKind> {
    layers: Vec<Layer<H>>,
    corrected: bool,
}

impl<H: HashKind> Graph<H> {
    pub fn parse(bytes: Vec<u8>) -> Option<Self> {
        Self::from_layers(vec![Layer::parse(bytes, &[])?])
    }

    fn from_layers(mut layers: Vec<Layer<H>>) -> Option<Self> {
        layers.last()?;
        // The newest layer with Bloom data sets the hash version, number of
        // hashes and bits per entry. An intervening layer may have no filters.
        if layers.len() > 1 {
            let mut settings = None;
            for layer in layers.iter_mut().rev() {
                let Some(header) = layer.bytes.row(&layer.chunks.filters, 0, 12) else { continue };
                let header = *header.first_chunk::<12>()?;
                if *settings.get_or_insert(header) != header {
                    layer.incompatible_bloom = true;
                    layer.chunks.filters = 0..0;
                    layer.chunks.index = 0..0;
                }
            }
        }
        let corrected = layers.iter().all(|l| !l.chunks.dates.is_empty());
        Some(Self { layers, corrected })
    }

    pub fn warn_incompatible_bloom(&self, warn: fn(&str)) {
        for layer in self.layers.iter().rev().filter(|layer| layer.incompatible_bloom) {
            warn(&format!(
                "warning: disabling Bloom filters for commit-graph layer '{}' due to incompatible settings",
                layer.checksum
            ));
        }
    }

    /// A graph is optional. Never expose part of an inconsistent chain.
    pub fn open(objects: &Path) -> Option<Self> {
        Self::read(objects, false, |_| {})
    }

    /// Repack can use the graph only as a hint for commits known to exist
    /// in a checked pack. Check all layers and reject zero, inverted and
    /// inconsistent generations before exposing any links to that walk.
    pub fn open_for_repack(objects: &Path) -> Option<Self> {
        let graph = Self::open(objects)?;
        if !graph.verify_checksums() {
            return None;
        }
        graph.check_repack_generations()?;
        Some(graph)
    }

    /// Append in the same order as the stored commit parser. A miss leaves
    /// the pending stack untouched for object-backed fallback.
    pub fn repack_links(&self, id: Id<H>, pending: &mut Vec<Id<H>>) -> bool {
        self.append_links(id, pending, true)
    }

    /// Append only the parents of a packed commit during incremental placement.
    pub fn repack_parents(&self, id: Id<H>, pending: &mut Vec<Id<H>>) -> bool {
        self.append_links(id, pending, false)
    }

    fn append_links(&self, id: Id<H>, pending: &mut Vec<Id<H>>, tree: bool) -> bool {
        let Ok(Some(entry)) = self.find(id) else { return false };
        let start = pending.len();
        if tree {
            pending.push(entry.tree);
        }
        for parent in self.parents(&entry) {
            let Some(id) = parent else {
                pending.truncate(start);
                return false;
            };
            pending.push(id);
        }
        true
    }

    /// Walks touch only selected rows. Maintenance and explicit verification
    /// keep the eager open above, including its full structural validation.
    pub fn open_for_walk(objects: &Path) -> Option<Self> {
        Self::open_for_walk_with_warnings(objects, |_| {})
    }

    /// Keep graph diagnostics separate from the object-backed walk fallback.
    pub fn open_for_walk_with_warnings(objects: &Path, warn: fn(&str)) -> Option<Self> {
        Self::read(objects, true, warn)
    }

    fn read(objects: &Path, paged: bool, warn: fn(&str)) -> Option<Self> {
        let image = |path: &Path| {
            if paged { Some(Image::Paged(pages::Pages::open(path)?)) } else { Some(Image::Full(fs::read(path).ok()?)) }
        };
        let mut path = std::path::PathBuf::with_capacity(
            objects.as_os_str().len() + 1 + "info/commit-graphs/commit-graph-chain".len(),
        );
        path.push(objects);
        path.push("info/commit-graph");
        if path.exists() {
            return Self::from_layers(vec![Layer::load_reporting(image(&path)?, &[], warn, path)?]);
        }
        path.set_file_name("commit-graphs");
        path.push("commit-graph-chain");
        let file = fs::File::open(&path).ok()?;
        let len = file.metadata().ok()?.len();
        let list = read_chain(file, len)?;
        path.pop();
        let mut layers = Vec::new();
        for line in list.strip_suffix(b"\n").unwrap_or(&list).split(|&b| b == b'\n') {
            let (id, name) = layer_name::<H>(line)?;
            let path = path.join(name);
            let layer = Layer::load_reporting(image(&path)?, &layers, warn, path)?;
            if id != layer.checksum {
                return None;
            }
            layers.push(layer);
        }
        let graph = Self::from_layers(layers)?;
        graph.warn_incompatible_bloom(warn);
        Some(graph)
    }

    /// Opening checks the layout and chain identities. Only explicit verification
    /// needs to hash the full contents of every layer.
    pub fn verify_checksums(&self) -> bool {
        self.verify_layer_checksums(false)
    }

    /// Data bytes fetched from all layers, including overlaps. Calculated
    /// on demand so the walk does not maintain statistics per lookup.
    pub fn bytes_read(&self) -> usize {
        self.layers
            .iter()
            .map(|layer| match &layer.bytes {
                Image::Full(bytes) => bytes.len(),
                Image::Paged(pages) => pages.bytes_read(),
            })
            .fold(0, usize::saturating_add)
    }

    pub fn layer_count(&self) -> usize {
        self.layers.len()
    }
    /// Git tests the first topological level in the newest layer, not its corrected date.
    pub fn has_generations(&self) -> bool {
        self.layers.last().and_then(|layer| layer.entry(0, false)).is_some_and(|entry| entry.generation != 0)
    }

    pub fn corrected_dates(&self) -> bool {
        self.corrected
    }
    pub fn use_topological_levels(&mut self) {
        self.corrected = false;
    }

    /// A cached commit can supply display metadata, not proof of object presence.
    pub fn contains_commit(&self, id: Id<H>) -> fori_core::Result<bool> {
        Ok(self.find(id)?.is_some())
    }

    /// Within one layer, parents already name graph rows. Avoid translating
    /// each row into an object ID and binary-searching for it again.
    pub(crate) fn is_ancestor(&self, ancestor: Id<H>, tip: Id<H>) -> Option<bool> {
        let [layer] = self.layers.as_slice() else { return None };
        let target = layer.locate(ancestor)?;
        let floor = layer.entry(target, self.corrected)?.generation;
        let start = layer.locate(tip)?;
        if floor == 0 {
            return None;
        }
        let mut stack = vec![start];
        let mut seen = std::collections::HashSet::new();
        while let Some(pos) = stack.pop() {
            if pos == target {
                return Some(true);
            }
            if !seen.insert(pos) {
                continue;
            }
            let row = layer.entry(pos, self.corrected)?;
            if row.generation == 0 {
                return None;
            }
            if row.generation >= floor {
                let begin = stack.len();
                for parent in row.parents() {
                    layer.id(parent)?;
                    stack.push(parent);
                }
                stack[begin..].reverse();
            }
        }
        Some(false)
    }

    pub(crate) fn find(&self, id: Id<H>) -> fori_core::Result<Option<Entry<'_, H>>> {
        for layer in self.layers.iter().rev() {
            let Some(local) = layer.locate(id) else { continue };
            if let Some(entry) = layer.entry(local, self.corrected) {
                return Ok(Some(entry));
            }
            // Git reads corrected dates lazily. Diagnose a bad overflow
            // pointer only when that commit is used, not at graph open.
            let chunks = &layer.chunks;
            if self.corrected
                && let Some(offset) = layer.bytes.row(&chunks.dates, local, 4).and_then(|row| word(row, 0))
                && dates::missing(offset, chunks.overflow.len())
            {
                return Err(fori_core::Error::invalid(if chunks.overflow.start == 0 {
                    "commit-graph requires overflow generation data but has none"
                } else {
                    "commit-graph overflow generation data is too small"
                }));
            }
        }
        Ok(None)
    }

    /// Count newly reached graph rows without resolving parents back to IDs.
    pub(crate) fn count_from(&self, pos: usize, seen: &mut Vec<u64>, stack: &mut Vec<usize>) -> Option<usize> {
        if seen.is_empty() {
            seen.resize(self.layers.last()?.end.div_ceil(64), 0);
        }
        stack.push(pos);
        let mut count = 0;
        while let Some(pos) = stack.pop() {
            let (layer, local) = self.resolve_parent(pos)?;
            let visited = &mut seen[pos / 64];
            let bit = 1 << (pos % 64);
            if *visited & bit != 0 {
                continue;
            }
            *visited |= bit;
            let entry = layer.entry(local, self.corrected)?;
            stack.extend(entry.parents());
            count += 1;
        }
        Some(count)
    }

    /// Follow graph positions for display only; the caller still checks the endpoint.
    pub fn nth_first_parent(&self, id: Id<H>, mut depth: usize) -> Option<Id<H>> {
        let last = self.layers.last()?;
        if depth >= last.end {
            return None;
        }
        let (mut layer, mut local) = self.layers.iter().rev().find_map(|layer| Some((layer, layer.locate(id)?)))?;
        while depth != 0 {
            let parent = layer.entry(local, self.corrected)?.parents().next()?;
            (layer, local) = self.resolve_parent(parent)?;
            depth -= 1;
        }
        Id::from_bytes(layer.id(local)?)
    }

    pub fn filter(&self, id: Id<H>) -> Option<Filter<'_>> {
        let (layer, local) = self.layers.iter().rev().find_map(|l| Some((l, l.locate(id)?)))?;
        Self::filter_in(layer, local)
    }

    pub(crate) fn filter_at(&self, position: usize) -> Option<Filter<'_>> {
        let (layer, local) = self.resolve_parent(position)?;
        Self::filter_in(layer, local)
    }

    fn filter_in(layer: &Layer<H>, local: usize) -> Option<Filter<'_>> {
        let c = &layer.chunks;
        let payload = c.filters.len().checked_sub(12)?;
        let pair = local.checked_sub(1).and_then(|prev| layer.bytes.rows(&c.index, prev..local + 1, 4));
        let offset = |i| {
            let value = match pair {
                Some(bytes) => word(bytes, usize::from(i == local))?,
                None => word(layer.bytes.row(&c.index, i, 4)?, 0)?,
            } as usize;
            if value > payload {
                (layer.warn)(&format!(
                    "warning: ignoring out-of-range offset ({value}) for changed-path filter at pos {i} of {} (chunk size: {})",
                    layer.path.display(),
                    c.filters.len()
                ));
                return None;
            }
            Some(value)
        };
        let end = offset(local)?;
        let start = if local == 0 { 0 } else { offset(local - 1)? };
        if start > end {
            (layer.warn)(&format!(
                "warning: ignoring decreasing changed-path index offsets ({start} > {end}) for positions {} and {local} of {}",
                local.saturating_sub(1),
                layer.path.display()
            ));
            return None;
        }
        let base = c.filters.start.checked_add(12)?;
        let range = base.checked_add(start)?..base.checked_add(end)?;
        Filter::from_bits(layer.bytes.row(&c.filters, 0, 12)?, layer.bytes.get(range)?)
    }

    fn resolve_parent(&self, pos: usize) -> Option<(&Layer<H>, usize)> {
        let layer = self.layers.get(self.layers.partition_point(|l| parents::before(l.end, pos)))?;
        Some((layer, parents::local(layer.start, pos)?))
    }

    pub(crate) fn parents<'a>(&'a self, entry: &'a Entry<'a, H>) -> impl Iterator<Item = Option<Id<H>>> + 'a {
        entry.parents().map(|pos| {
            let (layer, local) = self.resolve_parent(pos)?;
            Id::from_bytes(layer.id(local)?)
        })
    }
}
