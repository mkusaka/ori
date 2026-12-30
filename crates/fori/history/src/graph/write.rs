//! Verification reads commits directly. Using a History backed by the graph
//! under test would make the comparison circular.
use super::{Graph, HIGH, Layer, NONE};
use crate::Commit;
use fori_core::{Error, FileDigest, HashKind, Id, ObjectKind, Result};
use fori_odb::ObjectStore;
use std::collections::{HashMap, hash_map::Entry};
use std::fs;
use std::ops::Range;
use std::path::Path;

#[cfg(test)]
mod discovery_tests;
#[cfg(test)]
mod parent_tests;
#[cfg(test)]
mod repack_tests;

const MAX_LEVEL: u32 = (1 << 30) - 1;
const DATE_MASK: u64 = (1 << 34) - 1;

#[derive(Clone, Copy, Default)]
struct Generation {
    level: u32,
    date: u64,
}

struct Row<H: HashKind> {
    id: Id<H>,
    tree: Id<H>,
    time: u64,
    parents: Range<usize>,
    generation: Generation,
    position: u32,
}

// Existing positions come first. New positions refer to discovery order
// until serialization, when each row translates to its sorted position.
struct Plan<'a, H: HashKind> {
    base: Option<&'a Graph<H>>,
    start: usize,
    rows: Vec<Row<H>>,
    edges: Vec<u32>,
    order: Vec<usize>,
}

fn too_large() -> Error {
    Error::unsupported("commit-graph size limit")
}

impl<H: HashKind> Layer<H> {
    // Full layers checked every parent list on load. Paged bases (including
    // shallow verification) still need the complete entry check on demand.
    fn parent_generation(&self, local: usize, corrected: bool) -> Option<Generation> {
        let (time, level) = match &self.bytes {
            super::Image::Paged(_) => {
                let entry = self.entry(local, false)?;
                (entry.time, entry.generation)
            }
            super::Image::Full(_) => {
                let data = self.bytes.row(&self.chunks.data, local, H::LEN + 16)?.get(H::LEN..)?;
                self.dates(local, data, false)?
            }
        };
        let date = if corrected { self.corrected_date(local, time)? } else { time };
        Some(Generation { level: u32::try_from(level).ok()?, date })
    }

    fn parent_tree(&self, local: usize) -> Option<Id<H>> {
        match &self.bytes {
            super::Image::Full(_) => {
                Id::from_bytes(self.bytes.row(&self.chunks.data, local, H::LEN + 16)?.get(..H::LEN)?)
            }
            super::Image::Paged(_) => Some(self.entry(local, false)?.tree),
        }
    }
}

impl<H: HashKind> Graph<H> {
    fn position(&self, id: Id<H>) -> Option<usize> {
        #[cfg(test)]
        discovery_tests::SEARCHES.set(discovery_tests::SEARCHES.get() + 1);
        self.layers.iter().rev().find_map(|layer| layer.start.checked_add(layer.locate(id)?))
    }

    pub(super) fn check_repack_generations(&self) -> Option<()> {
        for layer in &self.layers {
            for local in 0..layer.end.checked_sub(layer.start)? {
                // Keep the raw level even on corrected chains. Exact level
                // succession also implies strict ordering on raw chains.
                let entry = layer.entry(local, false)?;
                let date = if self.corrected { layer.corrected_date(local, entry.time)? } else { entry.time };
                let mut highest = 0;
                for pos in entry.parents() {
                    let parent = self.generation_at(pos).ok()?;
                    if self.corrected && parent.date >= date {
                        return None;
                    }
                    highest = highest.max(parent.level);
                }
                if entry.generation != u64::from(highest) + 1 {
                    return None;
                }
            }
        }
        Some(())
    }

    fn generation_at(&self, pos: usize) -> Result<Generation> {
        let layer = self.layers.get(self.layers.partition_point(|l| l.end <= pos)).ok_or_else(invalid)?;
        let index = pos.checked_sub(layer.start).ok_or_else(invalid)?;
        layer.parent_generation(index, self.corrected).ok_or_else(invalid)
    }

    /// Test an automatic write threshold without sorting commits, computing
    /// generations, or walking past the requested number of new commits.
    pub fn needs_layer(store: &ObjectStore<H>, tips: &[Id<H>], base: Option<&Self>, limit: usize) -> Result<bool> {
        Ok(Plan::discover(store, tips, base, limit)?.rows.len() >= limit)
    }

    pub fn has_changed_paths(&self) -> bool {
        self.layers.iter().any(|layer| !layer.chunks.filters.is_empty())
    }

    /// Load a split base from the writer's snapshot. The caller can resolve
    /// layers in alternates and record the identity of each file it reads.
    pub fn open_split_for_write(chain: &[u8], mut read: impl FnMut(Id<H>, &str) -> Result<Vec<u8>>) -> Result<Self> {
        let mut layers = Vec::new();
        for line in chain.strip_suffix(b"\n").unwrap_or(chain).split(|&b| b == b'\n') {
            if layers.len() >= 256 {
                return Err(invalid());
            }
            let (id, name) = super::layer_name::<H>(line).ok_or_else(invalid)?;
            let layer = Layer::parse(read(id, &name)?, &layers).ok_or_else(invalid)?;
            if id != layer.checksum || !layer.checksum_matches() {
                return Err(invalid());
            }
            layers.push(layer);
        }
        Self::from_layers(layers).ok_or_else(invalid)
    }

    pub fn tip_count(&self) -> usize {
        self.layers.last().map_or(0, |layer| layer.end - layer.start)
    }

    /// Consume a top layer into the next write's input, retaining the
    /// remaining prefix with its original global positions.
    pub fn absorb_tip(mut self, tips: &mut Vec<Id<H>>) -> Option<Self> {
        let layer = self.layers.pop()?;
        tips.extend(
            (layer.start..layer.end).filter_map(|pos| Id::from_bytes(layer.id(pos.checked_sub(layer.start)?)?)),
        );
        Self::from_layers(self.layers)
    }

    pub fn layer_ids(&self) -> impl ExactSizeIterator<Item = Id<H>> + '_ {
        self.layers.iter().map(|layer| layer.checksum)
    }

    pub fn commit_ids(&self) -> impl Iterator<Item = Id<H>> + '_ {
        self.layers.iter().flat_map(|layer| {
            (layer.start..layer.end).filter_map(|pos| Id::from_bytes(layer.id(pos.checked_sub(layer.start)?)?))
        })
    }
}

#[cfg(test)]
mod generation_tests;

impl<'a, H: HashKind> Plan<'a, H> {
    fn intern(&mut self, slots: &mut HashMap<Id<H>, u32>, id: Id<H>) -> Result<u32> {
        // Each new row owns one slot. Bound the additional base hits so
        // scanning many already-covered refs cannot rebuild the base index.
        let cache_base = slots.len().saturating_sub(self.rows.len()) < 64;
        let vacant = match slots.entry(id) {
            Entry::Occupied(slot) => return Ok(*slot.get()),
            Entry::Vacant(slot) => slot,
        };
        if let Some(pos) = self.base.and_then(|base| base.position(id)) {
            let pos = u32::try_from(pos).map_err(|_| too_large())?;
            if cache_base {
                vacant.insert(pos);
            }
            return Ok(pos);
        }
        let pos = self.start.checked_add(self.rows.len()).filter(|&n| n < NONE as usize).ok_or_else(too_large)? as u32;
        vacant.insert(pos);
        self.rows.push(Row {
            id,
            tree: Id::null(),
            time: 0,
            parents: 0..0,
            generation: Generation::default(),
            position: pos,
        });
        Ok(pos)
    }

    fn discover(store: &ObjectStore<H>, tips: &[Id<H>], base: Option<&'a Graph<H>>, limit: usize) -> Result<Self> {
        let start = base.and_then(|graph| graph.layers.last()).map_or(0, |layer| layer.end);
        let mut plan = Self { base, start, rows: Vec::new(), edges: Vec::new(), order: Vec::new() };
        // A finite maintenance threshold consumes only the new row count.
        let building = limit == usize::MAX;
        let mut slots = HashMap::new();
        for &tip in tips {
            plan.intern(&mut slots, tip)?;
            if plan.rows.len() >= limit {
                return Ok(plan);
            }
        }
        let mut reader = store.reader();
        let mut buf = Vec::new();
        let mut cursor = 0;
        while let Some(row) = plan.rows.get(cursor) {
            let id = row.id;
            let parse_error = || Error::invalid(format!("unable to parse commit {id}"));
            match reader.read(&id, &mut buf) {
                Ok(ObjectKind::Commit) => (),
                Ok(_) => return Err(parse_error()),
                Err(err) if matches!(err.reason(), fori_core::Reason::Missing(_)) => return Err(parse_error()),
                Err(err) => return Err(err),
            }
            let first = plan.edges.len();
            let commit = Commit::<H>::collect(&buf, building, |parent| {
                if plan.rows.len() >= limit {
                    return Ok(());
                }
                let slot = plan.intern(&mut slots, parent)?;
                if building {
                    plan.edges.push(slot);
                }
                Ok(())
            })
            .map_err(|err| if matches!(err.reason(), fori_core::Reason::Corrupt(_)) { parse_error() } else { err })?;
            if plan.rows.len() >= limit {
                return Ok(plan);
            }
            if building {
                let row = plan.rows.get_mut(cursor).ok_or_else(invalid)?;
                row.tree = commit.tree;
                row.time = commit.time;
                row.parents = first..plan.edges.len();
            }
            cursor += 1;
        }
        Ok(plan)
    }

    fn collect(store: &ObjectStore<H>, tips: &[Id<H>], base: Option<&'a Graph<H>>) -> Result<Self> {
        let mut plan = Self::discover(store, tips, base, usize::MAX)?;
        let start = plan.start;
        plan.generations()?;
        plan.order.extend(0..plan.rows.len());
        plan.order.sort_unstable_by_key(|&i| plan.rows.get(i).map(|row| row.id));
        for (rank, &i) in plan.order.iter().enumerate() {
            plan.rows.get_mut(i).ok_or_else(invalid)?.position = (start + rank) as u32;
        }
        Ok(plan)
    }

    fn generations(&mut self) -> Result<()> {
        // Borrow the future sort buffer for the active path. Only merges
        // need a continuation: a single parent completes its child directly.
        let path = &mut self.order;
        debug_assert!(path.is_empty());
        path.reserve_exact(self.rows.len());
        let mut merges = Vec::new();
        let mut steps = 0usize;
        for mut index in 0..self.rows.len() {
            let row = self.rows.get_mut(index).ok_or_else(invalid)?;
            if row.generation.level != 0 {
                continue;
            }
            row.generation.level = HIGH;
            let mut range = row.parents.clone();
            let mut maximum = Generation::default();
            loop {
                let parent = if let Some(edge) = range.next() {
                    #[cfg(test)]
                    generation_tests::EDGES.set(generation_tests::EDGES.get() + 1);
                    let pos = *self.edges.get(edge).ok_or_else(invalid)? as usize;
                    if let Some(local) = pos.checked_sub(self.start) {
                        let parent = self.rows.get(local).ok_or_else(invalid)?.generation;
                        if parent.level == HIGH {
                            return Err(Error::corrupt("cycle in commit ancestry"));
                        }
                        if parent.level == 0 {
                            path.push(index);
                            if self.rows.get(index).ok_or_else(invalid)?.parents.len() > 1 {
                                merges.push((range.start, maximum));
                                #[cfg(test)]
                                generation_tests::observe(&merges);
                            }
                            index = local;
                            let row = self.rows.get_mut(index).ok_or_else(invalid)?;
                            row.generation.level = HIGH;
                            range = row.parents.clone();
                            maximum = Generation::default();
                            steps = steps.saturating_add(1);
                            continue;
                        }
                        parent
                    } else {
                        self.base.ok_or_else(invalid)?.generation_at(pos)?
                    }
                } else {
                    let row = self.rows.get_mut(index).ok_or_else(invalid)?;
                    row.generation.level = maximum.level.saturating_add(1).min(MAX_LEVEL);
                    row.generation.date = row.time.max(maximum.date.checked_add(1).ok_or_else(too_large)?);
                    steps = steps.saturating_add(1);
                    let Some(child) = path.pop() else { break };
                    let parent = row.generation;
                    index = child;
                    let edges = &self.rows.get(index).ok_or_else(invalid)?.parents;
                    if edges.len() == 1 {
                        // The exhausted range is also correct for this child.
                        maximum = parent;
                        continue;
                    }
                    let (next, saved) = merges.pop().ok_or_else(invalid)?;
                    range = next..edges.end;
                    maximum = saved;
                    parent
                };
                maximum.level = maximum.level.max(parent.level);
                maximum.date = maximum.date.max(parent.date);
            }
        }
        #[cfg(test)]
        generation_tests::STEPS.set(steps);
        fori_core::trace::number("commit-graph", "generation-dfs-steps", steps);
        Ok(())
    }

    fn position(&self, pos: u32) -> Result<u32> {
        match (pos as usize).checked_sub(self.start) {
            Some(local) => self.rows.get(local).map(|r| r.position).ok_or_else(invalid),
            None => Ok(pos),
        }
    }
}

// The diff visitor borrows its source immutably, but each graph writer
// owns one cursor so sibling trees can share an open pack and scratch.
struct Trees<'a, H: HashKind>(std::cell::RefCell<fori_odb::Reader<'a, H>>);

impl<H: HashKind> fori_diff::ReadTrees<H> for Trees<'_, H> {
    fn read_tree(&self, id: Id<H>, out: &mut Vec<u8>) -> Result<()> {
        if self.0.try_borrow_mut().map_err(|_| invalid())?.read(&id, out)? != ObjectKind::Tree {
            return Err(invalid());
        }
        Ok(())
    }
}

/// Settings shared by the data header and every filter in a layer.
#[derive(Clone, Copy)]
pub struct BloomWrite<'a, H: HashKind> {
    pub version: u32,
    pub hashes: u32,
    pub bits: u32,
    pub max_paths: usize,
    pub limit: Option<usize>,
    pub prior: Option<&'a Graph<H>>,
}

impl<H: HashKind> BloomWrite<'_, H> {
    pub fn validate(&self) -> Result<()> {
        if !matches!(self.version, 1 | 2)
            || !(1..=64).contains(&self.hashes)
            || !(1..=64).contains(&self.bits)
            || self.max_paths > 65536
        {
            return Err(Error::unsupported("Bloom filter settings"));
        }
        Ok(())
    }

    pub fn new(version: u32) -> Self {
        Self { version, hashes: 7, bits: 10, max_paths: 512, limit: None, prior: None }
    }
}

impl<H: HashKind> Graph<H> {
    // A reader can ignore one backward offset. A writer must reject the
    // entire cache: repeated overlapping slices could inflate a tiny BDAT
    // into an arbitrarily large output, even with a valid graph digest.
    fn reusable_filters(&self) -> bool {
        self.verify_checksums()
            && self.layers.iter().all(|layer| {
                let chunks = &layer.chunks;
                if chunks.filters.is_empty() {
                    return true;
                }
                let Some(size) = chunks.filters.len().checked_sub(12) else { return false };
                let Some(count) = layer.end.checked_sub(layer.start) else { return false };
                if count.checked_mul(4) != Some(chunks.index.len()) {
                    return false;
                }
                let mut prior = 0;
                for i in 0..count {
                    let Some(end) = layer.bytes.row(&chunks.index, i, 4).and_then(|raw| super::word(raw, 0)) else {
                        return false;
                    };
                    if end < prior || end as usize > size {
                        return false;
                    }
                    prior = end;
                }
                true
            })
    }

    pub fn bloom_parameters(&self) -> Option<(u32, u32, u32)> {
        let layer = self.layers.last()?;
        let header = layer.bytes.row(&layer.chunks.filters, 0, 12)?;
        Some((super::word(header, 0)?, super::word(header, 1)?, super::word(header, 2)?))
    }
}

#[derive(Default)]
struct Filters {
    ends: Vec<u8>,
    data: Vec<u8>,
}

#[cfg(test)]
mod path_tests;

#[derive(Default)]
struct Paths {
    bytes: Vec<u8>,
    ranges: Vec<Range<usize>>,
}

impl Paths {
    fn append<H: HashKind>(
        &mut self,
        trees: &impl fori_diff::ReadTrees<H>,
        old: Option<Id<H>>,
        new: Id<H>,
        settings: &BloomWrite<'_, H>,
        data: &mut Vec<u8>,
        upgrade: Option<&[u8]>,
    ) -> Result<bool> {
        self.bytes.clear();
        self.ranges.clear();
        // Each path and each of its directory prefixes contributes once.
        // Store ranges into one slab instead of a heap string per prefix.
        let mut large = false;
        let mut previous = 0;
        let mut ordered = true;
        let result = fori_diff::tree_to_tree(trees, old, Some(new), |change| {
            // Adjacent changes usually share a directory. Its prefixes have
            // already contributed and need not repeatedly trigger sorting.
            let start = self.bytes.len();
            let prior = self.bytes.get(previous..).ok_or_else(invalid)?;
            let mut shared = prior.iter().zip(change.path).take_while(|(a, b)| a == b).count();
            // New prefixes grow up to the leaf. Only the first can sort
            // before the prior leaf (e.g. "a.txt" followed by "a/file").
            if change.path.get(shared) == Some(&b'/') {
                if shared == prior.len() {
                    // The preceding file already contributed this directory.
                    shared += 1;
                } else {
                    ordered = false;
                }
            } else if prior.get(shared) >= change.path.get(shared) {
                ordered = false;
            }
            previous = start;
            self.bytes.extend_from_slice(change.path);
            let suffix = change.path.get(shared..).ok_or_else(invalid)?;
            for i in memchr::memchr_iter(b'/', suffix) {
                self.ranges.push(start..start + shared + i);
            }
            self.ranges.push(start..self.bytes.len());
            if self.ranges.len() > settings.max_paths {
                if !ordered {
                    self.dedup();
                }
                if self.ranges.len() > settings.max_paths {
                    large = true;
                    return Err(too_large());
                }
            }
            Ok(())
        });
        if large {
            data.push(0xff);
            return Ok(false);
        }
        result?;
        // Both hash versions agree on ASCII. Check *all* changed names,
        // including deletions, before carrying bits across versions.
        if let Some(bits) = upgrade
            && self.bytes.is_ascii()
        {
            data.extend_from_slice(bits);
            return Ok(true);
        }
        if !ordered {
            self.dedup();
        }
        let start = data.len();
        let length = self.ranges.len().checked_mul(settings.bits as usize).ok_or_else(too_large)?.div_ceil(8).max(1);
        data.resize(start.checked_add(length).ok_or_else(too_large)?, 0);
        let bits = data.get_mut(start..).ok_or_else(invalid)?;
        for range in &self.ranges {
            let path = self.bytes.get(range.clone()).ok_or_else(invalid)?;
            let (a, b) = super::bloom::hashes(path, settings.version);
            for i in 0..settings.hashes {
                let bit = a.wrapping_add(b.wrapping_mul(i)) as usize % (length * 8);
                *bits.get_mut(bit / 8).ok_or_else(invalid)? |= 1 << (bit % 8);
            }
        }
        Ok(false)
    }

    fn dedup(&mut self) {
        #[cfg(test)]
        path_tests::SORTED.set(path_tests::SORTED.get() + self.ranges.len());
        let key = |r: &Range<usize>| self.bytes.get(r.clone());
        self.ranges.sort_unstable_by(|a, b| key(a).cmp(&key(b)));
        self.ranges.dedup_by(|a, b| key(a) == key(b));
    }
}

#[cfg(test)]
mod encode_tests;

fn emit(chunk: &mut &mut [u8], bytes: &[u8]) -> Result<()> {
    chunk.split_off_mut(..bytes.len()).ok_or_else(invalid)?.copy_from_slice(bytes);
    Ok(())
}

fn put(output: &mut Vec<u8>, n: u32) {
    output.extend_from_slice(&n.to_be_bytes());
}

impl<H: HashKind> Plan<'_, H> {
    fn sorted(&self) -> impl Iterator<Item = &Row<H>> {
        #[cfg(test)]
        encode_tests::VISITS.set(encode_tests::VISITS.get() + self.order.len());
        self.order.iter().filter_map(|&i| self.rows.get(i))
    }

    fn filter_cutoff(
        &self,
        limit: usize,
        corrected: bool,
        mut needs: impl FnMut(Id<H>) -> bool,
    ) -> Option<(u64, u64, u32)> {
        if limit >= self.rows.len() {
            return None;
        }
        if limit == 0 {
            // Cached filters are copied before applying this inclusive bound.
            return Some((0, 0, 0));
        }
        let keep = limit + 1;
        let batch = keep.saturating_mul(2);
        let key = |row: &&Row<H>| row.priority(corrected);
        let mut candidates = Vec::new();
        for row in self.rows.iter().filter(|r| needs(r.id)) {
            if candidates.len() == batch {
                // Later rows can only lower the first skipped key. Discard
                // the upper half and amortize selection over the next batch.
                candidates.select_nth_unstable_by_key(limit, key);
                candidates.truncate(keep);
            }
            candidates.push(row);
            #[cfg(test)]
            budget_tests::observe(&candidates);
        }
        if candidates.len() <= limit {
            return None;
        }
        let (_, first_skipped, _) = candidates.select_nth_unstable_by_key(limit, key);
        Some(key(first_skipped))
    }

    fn filters(&self, store: &ObjectStore<H>, settings: BloomWrite<'_, H>, corrected: bool) -> Result<Filters> {
        settings.validate()?;
        let BloomWrite { version, hashes, bits, max_paths, limit, prior } = settings;
        let mut filters = Filters::default();
        for value in [version, hashes, bits] {
            put(&mut filters.data, value);
        }
        let prior = prior.filter(|graph| graph.reusable_filters());
        let cached = |id| prior?.filter(id).filter(|f| f.hashes() == hashes && f.bytes().len() <= 65536);
        let cutoff = limit.and_then(|limit| {
            self.filter_cutoff(limit, corrected, |id| cached(id).is_none_or(|f| f.version() != version))
        });
        let (mut skipped, mut empty, mut large, mut upgraded) = (0usize, 0usize, 0usize, 0usize);
        let mut paths = Paths::default();
        let trees = Trees(std::cell::RefCell::new(store.reader()));
        for row in self.sorted() {
            let previous = cached(row.id);
            if let Some(existing) = previous.filter(|f| f.version() == version) {
                filters.data.extend_from_slice(existing.bytes());
                skipped = skipped.saturating_add(1);
                put(&mut filters.ends, u32::try_from(filters.data.len() - 12).map_err(|_| too_large())?);
                continue;
            }
            if cutoff.is_some_and(|first| row.priority(corrected) >= first) {
                skipped = skipped.saturating_add(1);
                // A repeated BIDX end offset denotes an absent filter, not
                // a negative answer for every path.
                put(&mut filters.ends, u32::try_from(filters.data.len() - 12).map_err(|_| too_large())?);
                continue;
            }
            let first = self.edges.get(row.parents.clone()).ok_or_else(invalid)?.first();
            let old = if let Some(&position) = first {
                let pos = position as usize;
                Some(if let Some(i) = pos.checked_sub(self.start) {
                    self.rows.get(i).ok_or_else(invalid)?.tree
                } else {
                    let base = self.base.ok_or_else(invalid)?;
                    let layer = base.layers.get(base.layers.partition_point(|l| l.end <= pos)).ok_or_else(invalid)?;
                    layer.parent_tree(pos.checked_sub(layer.start).ok_or_else(invalid)?).ok_or_else(invalid)?
                })
            } else {
                None
            };
            if paths.append(&trees, old, row.tree, &settings, &mut filters.data, previous.map(|f| f.bytes()))? {
                upgraded = upgraded.saturating_add(1);
            } else if paths.ranges.is_empty() {
                empty = empty.saturating_add(1);
            } else if paths.ranges.len() > max_paths {
                large = large.saturating_add(1);
            }
            put(&mut filters.ends, u32::try_from(filters.data.len() - 12).map_err(|_| too_large())?);
        }
        for (key, value) in [
            ("filter-computed", self.rows.len().saturating_sub(skipped).saturating_sub(upgraded)),
            ("filter-not-computed", skipped),
            ("filter-trunc-empty", empty),
            ("filter-trunc-large", large),
            ("filter-upgraded", upgraded),
        ] {
            fori_core::trace::number("commit-graph", key, value);
        }
        fori_core::trace::metrics(
            "bloom",
            "settings",
            &[
                ("hash_version", u64::from(version)),
                ("num_hashes", u64::from(hashes)),
                ("bits_per_entry", u64::from(bits)),
                ("max_changed_paths", max_paths as u64),
            ],
        );
        Ok(filters)
    }

    fn encode(&self, corrected: bool, filters: Option<Filters>) -> Result<GraphImage<H>> {
        let count = self.rows.len();
        let depth = self.base.map_or(0, Graph::layer_count);
        let mut extra = 0usize;
        let mut overflow = 0usize;
        let mut fan = [0u32; 256];
        for row in &self.rows {
            let byte = *row.id.as_bytes().first().ok_or_else(invalid)?;
            let bucket = fan.get_mut(usize::from(byte)).ok_or_else(invalid)?;
            *bucket += 1;
            if row.parents.len() > 2 {
                extra = extra.checked_add(row.parents.len() - 1).ok_or_else(too_large)?;
            }
            if corrected && row.offset()? >= u64::from(HIGH) {
                overflow += 1;
            }
        }
        if extra >= HIGH as usize {
            return Err(too_large());
        }
        let names_len = count.checked_mul(H::LEN).ok_or_else(too_large)?;
        let data_len = count.checked_mul(H::LEN + 16).ok_or_else(too_large)?;
        let dates_len = if corrected { count.checked_mul(4).ok_or_else(too_large)? } else { 0 };
        let overflow_len = overflow.checked_mul(8).ok_or_else(too_large)?;
        let extra_len = extra.checked_mul(4).ok_or_else(too_large)?;
        let mut chunks = vec![(*b"OIDF", 1024), (*b"OIDL", names_len), (*b"CDAT", data_len)];
        if corrected {
            chunks.push((*b"GDA2", dates_len));
        }
        if overflow > 0 {
            chunks.push((*b"GDO2", overflow_len));
        }
        if extra > 0 {
            chunks.push((*b"EDGE", extra_len));
        }
        let row_chunks = chunks.len();
        if let Some(filters) = &filters {
            chunks.push((*b"BIDX", filters.ends.len()));
            chunks.push((*b"BDAT", filters.data.len()));
        }
        if depth > 0 {
            chunks.push((*b"BASE", depth.checked_mul(H::LEN).ok_or_else(too_large)?));
        }
        let mut out = b"CGPH\x01".to_vec();
        out.push(if H::LEN == 20 { 1 } else { 2 });
        out.push(u8::try_from(chunks.len()).map_err(|_| too_large())?);
        out.push(u8::try_from(depth).map_err(|_| too_large())?);
        let mut cursor = 8 + 12 * (chunks.len() + 1);
        let mut rows_end = 0;
        for (i, (key, len)) in chunks.into_iter().chain([([0; 4], 0)]).enumerate() {
            if i == row_chunks {
                rows_end = cursor;
            }
            out.extend_from_slice(&key);
            out.extend_from_slice(&(cursor as u64).to_be_bytes());
            cursor = cursor.checked_add(len).ok_or_else(too_large)?;
        }
        out.try_reserve_exact(cursor.checked_add(H::LEN).and_then(|n| n.checked_sub(out.len())).ok_or_else(too_large)?)
            .map_err(|_| too_large())?;
        let mut total = 0;
        for bucket in fan {
            total += bucket;
            put(&mut out, total);
        }
        // Fill disjoint chunks in the final image while each sorted row is hot.
        let start = out.len();
        out.resize(rows_end, 0);
        let payload = out.get_mut(start..).ok_or_else(invalid)?;
        let (mut names, rest) = payload.split_at_mut_checked(names_len).ok_or_else(invalid)?;
        let (mut data, rest) = rest.split_at_mut_checked(data_len).ok_or_else(invalid)?;
        let (mut dates, rest) = rest.split_at_mut_checked(dates_len).ok_or_else(invalid)?;
        let (mut wide, mut edges) = rest.split_at_mut_checked(overflow_len).ok_or_else(invalid)?;
        for row in self.sorted() {
            emit(&mut names, row.id.as_bytes())?;
            emit(&mut data, row.tree.as_bytes())?;
            let parents = self.edges.get(row.parents.clone()).ok_or_else(invalid)?;
            let first = parents.first().map(|&p| self.position(p)).transpose()?.unwrap_or(NONE);
            emit(&mut data, &first.to_be_bytes())?;
            let second = match parents {
                [] | [_] => NONE,
                [_, p] => self.position(*p)?,
                [_, rest @ ..] => {
                    let index = extra.checked_sub(edges.len() / 4).ok_or_else(invalid)?;
                    let (last, rest) = rest.split_last().ok_or_else(invalid)?;
                    for &p in rest {
                        emit(&mut edges, &self.position(p)?.to_be_bytes())?;
                    }
                    emit(&mut edges, &(self.position(*last)? | HIGH).to_be_bytes())?;
                    index as u32 | HIGH
                }
            };
            emit(&mut data, &second.to_be_bytes())?;
            let packed = u64::from(row.generation.level) << 34 | (row.time & DATE_MASK);
            emit(&mut data, &packed.to_be_bytes())?;
            if corrected {
                let delta = row.offset()?;
                let value = if delta < u64::from(HIGH) {
                    delta as u32
                } else {
                    let index = overflow.checked_sub(wide.len() / 8).ok_or_else(invalid)?;
                    emit(&mut wide, &delta.to_be_bytes())?;
                    HIGH | index as u32
                };
                emit(&mut dates, &value.to_be_bytes())?;
            }
        }
        if !names.is_empty() || !data.is_empty() || !dates.is_empty() || !wide.is_empty() || !edges.is_empty() {
            return Err(invalid());
        }
        if let Some(filters) = filters {
            out.extend_from_slice(&filters.ends);
            out.extend_from_slice(&filters.data);
        }
        if let Some(base) = self.base {
            for id in base.layer_ids() {
                out.extend_from_slice(id.as_bytes());
            }
        }
        if out.len() != cursor {
            return Err(invalid());
        }
        let mut digest = H::File::default();
        digest.update(&out);
        let checksum = digest.finish();
        out.extend_from_slice(checksum.as_bytes());
        Ok(GraphImage { bytes: out, checksum, count })
    }
}

#[cfg(test)]
mod budget_tests;

impl<H: HashKind> Row<H> {
    // Git commit_gen_cmp orders by generation then date. Plan::collect
    // assigns positions in object ID order, breaking ties without copying IDs.
    fn priority(&self, corrected: bool) -> (u64, u64, u32) {
        let generation = if corrected { self.generation.date } else { u64::from(self.generation.level) };
        (generation, self.time, self.position)
    }

    fn offset(&self) -> Result<u64> {
        self.generation.date.checked_sub(self.time & DATE_MASK).ok_or_else(invalid)
    }
}

impl<H: HashKind> Graph<H> {
    /// Build a complete candidate, leaving publication to the command driver.
    pub fn encode_layer(
        store: &ObjectStore<H>,
        tips: &[Id<H>],
        base: Option<&Self>,
        corrected: bool,
        changed_paths: Option<u32>,
    ) -> Result<Option<GraphImage<H>>> {
        Self::encode_layer_with_budget(store, tips, base, corrected, changed_paths.map(BloomWrite::new))
    }

    /// For commit input, bound new Bloom filters without dropping coverage
    /// from prior layers absorbed by the write.
    pub fn encode_layer_with_budget(
        store: &ObjectStore<H>,
        tips: &[Id<H>],
        base: Option<&Self>,
        corrected: bool,
        changed_paths: Option<BloomWrite<'_, H>>,
    ) -> Result<Option<GraphImage<H>>> {
        if let Some(graph) = base
            && !graph.verify_checksums()
        {
            return Err(invalid());
        }
        let plan = Plan::collect(store, tips, base)?;
        if plan.rows.is_empty() {
            return Ok(None);
        }
        let corrected = corrected && base.is_none_or(Graph::corrected_dates);
        let filters = changed_paths.map(|settings| plan.filters(store, settings, corrected)).transpose()?;
        plan.encode(corrected, filters).map(Some)
    }
}

pub struct GraphImage<H: HashKind> {
    pub bytes: Vec<u8>,
    pub checksum: Id<H>,
    pub count: usize,
}

pub struct GraphCheck {
    pub checked_commits: usize,
    pub chain_warning: Option<String>,
    pub complete: bool,
    pub checksums_match: bool,
    pub problem: Option<Error>,
    pub invalid_parent: Option<u32>,
}

fn invalid() -> Error {
    Error::corrupt("invalid commit-graph")
}

// The walk reader can silently discard an unusable graph. The verifier
// must distinguish a wrong file type from an unsupported version or a
// malformed chunk directory before delegating to that reader.
fn check_header<H: HashKind>(data: &[u8]) -> Result<()> {
    if data.len() < 8 + 4 * 12 + 1024 + H::LEN {
        return Err(Error::invalid("commit-graph file is too small"));
    }
    let [a, b, c, d, version, hash, count, _, rest @ ..] = data else { return Err(invalid()) };
    let signature = u32::from_be_bytes([*a, *b, *c, *d]);
    if signature != u32::from_be_bytes(*b"CGPH") {
        return Err(Error::invalid(format!("commit-graph signature {signature:X} does not match signature 43475048")));
    }
    if *version != 1 {
        return Err(Error::invalid(format!("commit-graph version {version:X} does not match version 1")));
    }
    let expected = if H::LEN == 20 { 1 } else { 2 };
    if *hash != expected {
        return Err(Error::invalid(format!("commit-graph hash version {hash:X} does not match version {expected}")));
    }
    let (entries, tail) = rest
        .split_at_checked(usize::from(*count) * 12)
        .ok_or_else(|| Error::invalid(format!("commit-graph file is too small to hold {count} chunks")))?;
    let last = u32::from_be_bytes(*tail.first_chunk().ok_or_else(invalid)?);
    let (entries, _) = entries.as_chunks::<12>();
    if entries.iter().any(|row| row.starts_with(&[0; 4])) {
        return Err(Error::invalid("terminating chunk id appears earlier than expected"));
    }
    if last != 0 {
        return Err(Error::invalid(format!("final chunk has non-zero id {last:x}")));
    }
    for (key, name) in [(b"OIDF", "OID fanout"), (b"OIDL", "OID lookup"), (b"CDAT", "commit data")] {
        if !entries.iter().any(|row| row.starts_with(key)) {
            return Err(Error::invalid(format!("commit-graph required {name} chunk missing or corrupted")));
        }
    }
    let end = data.len().checked_sub(H::LEN).ok_or_else(invalid)?;
    let chunks = super::Chunks::parse(data, *count, end).ok_or_else(invalid)?;
    let fan = data.get(chunks.fanout).ok_or_else(invalid)?;
    if fan.len() != 1024 {
        return Err(Error::invalid("commit-graph required OID fanout chunk missing or corrupted"));
    }
    if !fan.as_chunks::<4>().0.is_sorted() {
        return Err(Error::invalid(
            "commit-graph fanout values out of order\nerror: commit-graph required OID fanout chunk missing or corrupted",
        ));
    }
    let rows = super::word(fan, 255).ok_or_else(invalid)? as usize;
    if rows.checked_mul(H::LEN) != Some(chunks.ids.len()) {
        return Err(Error::invalid(
            "commit-graph OID lookup chunk is the wrong size\nerror: commit-graph required OID lookup chunk missing or corrupted",
        ));
    }
    if rows.checked_mul(H::LEN + 16) != Some(chunks.data.len()) {
        return Err(Error::invalid("commit-graph required commit data chunk missing or corrupted"));
    }
    Ok(())
}

fn extended_layer<H: HashKind>(
    bytes: &[u8],
    id: Id<H>,
    bases: &[Layer<H>],
    tip: bool,
    shallow: bool,
) -> Option<GraphCheck> {
    let terminal = 8 + 12 * usize::from(*bytes.get(6)?);
    let end = usize::try_from(super::wide(bytes.get(terminal + 4..)?, 0)?).ok()?;
    let (body, trailer) = bytes.split_at_checked(bytes.len().checked_sub(H::LEN)?)?;
    if end >= body.len() || trailer == id.as_bytes() {
        return None;
    }
    let layer = Layer::<H>::parse(bytes.get(..end.checked_add(H::LEN)?)?.to_vec(), bases)?;
    if layer.checksum != id || !layer.checksum_matches() {
        return None;
    }
    let mut digest = H::File::default();
    digest.update(body);
    if digest.finish().as_bytes() == trailer {
        return None;
    }
    Some(GraphCheck {
        checked_commits: if shallow { layer.end - layer.start } else { layer.end },
        chain_warning: (!tip).then(|| {
            "warning: commit-graph chain does not match\nwarning: unable to find all commit-graph files".to_owned()
        }),
        complete: tip,
        checksums_match: false,
        problem: None,
        invalid_parent: None,
    })
}

// A corrupt whole graph must never become a walk source. Inspect its rows
// directly for diagnostics when the normal checked parser rejected it.
fn rejected<H: HashKind>(store: &ObjectStore<H>, data: &[u8]) -> Result<GraphCheck> {
    let (body, trailer) =
        data.split_at_checked(data.len().checked_sub(H::LEN).ok_or_else(invalid)?).ok_or_else(invalid)?;
    let chunks = super::Chunks::parse(data, *data.get(6).ok_or_else(invalid)?, body.len()).ok_or_else(invalid)?;
    let mut digest = H::File::default();
    digest.update(body);
    let mut result = GraphCheck {
        checked_commits: 0,
        chain_warning: None,
        complete: true,
        checksums_match: digest.finish().as_bytes() == trailer,
        problem: None,
        invalid_parent: None,
    };
    let ids = data.get(chunks.ids).ok_or_else(invalid)?;
    let records = data.get(chunks.data).ok_or_else(invalid)?;
    let count = ids.len() / H::LEN;
    let extra = data.get(chunks.extra).ok_or_else(invalid)?;
    for bytes in extra.as_chunks::<4>().0 {
        let pos = u32::from_be_bytes(*bytes) & !HIGH;
        if pos as usize >= count {
            result.invalid_parent = Some(pos);
            return Ok(result);
        }
    }
    let mut previous = None;
    for (i, (oid, row)) in ids.chunks_exact(H::LEN).zip(records.chunks_exact(H::LEN + 16)).enumerate() {
        let id = Id::<H>::from_bytes(oid).ok_or_else(invalid)?;
        if let Some(prev) = previous
            && prev >= id
        {
            result.problem = Some(Error::invalid(format!("commit-graph has incorrect OID order: {prev} then {id}")));
            return Ok(result);
        }
        previous = Some(id);
        let parents = row.get(H::LEN..).ok_or_else(invalid)?;
        for j in 0..2 {
            let pos = super::word(parents, j).ok_or_else(invalid)?;
            if pos == NONE || (j == 1 && pos >= HIGH) {
                continue;
            }
            if pos as usize >= count {
                result.invalid_parent = Some(pos);
                return Ok(result);
            }
            if pos as usize == i {
                let mut buf = Vec::new();
                if store.read(&id, &mut buf)? != ObjectKind::Commit {
                    return Err(invalid());
                }
                let commit = Commit::<H>::parse(&buf)?;
                let message = match commit.parents().nth(j) {
                    Some(parent) => format!("commit-graph parent for {id} is {id} != {parent}"),
                    None => format!("commit-graph parent list for commit {id} is too long"),
                };
                result.problem = Some(Error::invalid(message));
                return Ok(result);
            }
        }
    }
    Err(invalid())
}

impl<H: HashKind> Layer<H> {
    pub(super) fn checksum_matches(&self) -> bool {
        let Some(len) = self.bytes.len().checked_sub(H::LEN) else { return false };
        let mut digest = H::File::default();
        for start in (0..len).step_by(4096) {
            let Some(body) = self.bytes.get(start..start.saturating_add(4096).min(len)) else { return false };
            digest.update(body);
        }
        digest.finish() == self.checksum
    }
}

impl<H: HashKind> Graph<H> {
    /// Only the verifier may examine an incomplete prefix. Neither a walk
    /// nor a writer gets a Graph value for a broken chain.
    pub fn check_files(store: &ObjectStore<H>, objects: &Path, shallow: bool) -> Result<GraphCheck> {
        let info = objects.join("info");
        let single = info.join("commit-graph");
        let mut chain_warning = None;
        let graph = if single.try_exists().map_err(|e| Error::io("stat", &single, e))? {
            let data = fs::read(&single).map_err(|e| Error::io("read", &single, e))?;
            check_header::<H>(&data)?;
            let Some(parsed) = Self::parse(data) else {
                let bytes = fs::read(&single).map_err(|e| Error::io("read", &single, e))?;
                check_header::<H>(&bytes)?;
                return rejected(store, &bytes);
            };
            parsed
        } else {
            let chain = info.join("commit-graphs/commit-graph-chain");
            let absent = GraphCheck {
                checked_commits: 0,
                chain_warning: None,
                complete: true,
                checksums_match: true,
                problem: None,
                invalid_parent: None,
            };
            match fs::metadata(&chain) {
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(absent),
                Err(e) => return Err(Error::io("stat", &chain, e)),
                Ok(meta) if meta.len() == 0 => return Ok(absent),
                Ok(meta) if meta.len() > 256 * 66 => return Err(invalid()),
                Ok(_) => (),
            }
            let data = fs::read(&chain).map_err(|e| Error::io("read", &chain, e))?;
            let mut layers = Vec::new();
            let mut lines = data.strip_suffix(b"\n").unwrap_or(&data).split(|&b| b == b'\n').peekable();
            let missing = "warning: unable to find all commit-graph files";
            let mismatch = "warning: commit-graph chain does not match";
            while let Some(line) = lines.next() {
                let Some((id, name)) = super::layer_name::<H>(line) else {
                    chain_warning = Some(format!(
                        "warning: invalid commit-graph chain: line '{}' not a hash",
                        String::from_utf8_lossy(line)
                    ));
                    break;
                };
                let name = Path::new("info/commit-graphs").join(name);
                let mut issue = None;
                let mut damaged = None;
                let layer = store.dirs().find_map(|dir| {
                    let path = dir.join(&name);
                    // Shallow verification needs the base headers and those
                    // parent rows referenced by the tip, not a full row scan.
                    if shallow
                        && lines.peek().is_some()
                        && let Some(pages) = super::pages::Pages::open(&path)
                        && let Some(layer) = Layer::load(super::Image::Paged(pages), &layers)
                    {
                        return Some(layer);
                    }
                    let bytes = fs::read(&path).ok()?;
                    if let Err(err) = check_header::<H>(&bytes) {
                        issue = Some(format!("error: {err}"));
                        // Git can read the declared chunks even if a stray
                        // write extended the file beyond its original trailer.
                        // Diagnose only; never pass a shortened image to walks.
                        damaged = extended_layer(&bytes, id, &layers, lines.peek().is_none(), shallow);
                        return None;
                    }
                    let layer = Layer::parse(bytes, &layers);
                    if layer.is_none() && layers.is_empty() {
                        // Full row validation can fail before the verifier
                        // reports a bad checksum or invalid parent position.
                        let bytes = fs::read(&path).ok()?;
                        check_header::<H>(&bytes).ok()?;
                        damaged = rejected(store, &bytes).ok().filter(|r| !r.checksums_match);
                    }
                    if layer.is_none() && !layers.is_empty() {
                        issue = Some(mismatch.to_owned());
                    }
                    layer
                });
                let Some(layer) = layer else {
                    if let Some(report) = damaged {
                        return Ok(report);
                    }
                    chain_warning = Some(issue.map_or_else(|| missing.to_owned(), |s| format!("{s}\n{missing}")));
                    break;
                };
                let matches = layer.checksum == id;
                layers.push(layer);
                if !matches {
                    if lines.peek().is_some() || layers.last().is_some_and(Layer::checksum_matches) {
                        chain_warning = Some(format!("{mismatch}\n{missing}"));
                    }
                    break;
                }
            }
            let Some(graph) = Self::from_layers(layers) else {
                return Ok(GraphCheck { complete: false, chain_warning, ..absent });
            };
            graph
        };
        let checksums_match = graph.verify_layer_checksums(shallow);
        let problem = graph.verify_commits(store, shallow).err();
        let checked_commits = if shallow { graph.tip_count() } else { graph.layers.last().map_or(0, |l| l.end) };
        Ok(GraphCheck {
            checked_commits,
            complete: chain_warning.is_none(),
            chain_warning,
            checksums_match,
            problem,
            invalid_parent: None,
        })
    }

    pub fn verify_layer_checksums(&self, shallow: bool) -> bool {
        self.layers.iter().rev().take(if shallow { 1 } else { self.layers.len() }).all(Layer::checksum_matches)
    }

    /// Verify parents, generation constraints, dates and trees against the ODB.
    /// A shallow check still follows parent positions into the base layers.
    pub fn verify_commits(&self, store: &ObjectStore<H>, shallow: bool) -> Result<()> {
        let mut reader = store.reader();
        let mut buf = Vec::new();
        for layer in self.layers.iter().rev().take(if shallow { 1 } else { self.layers.len() }) {
            let mut zero = None;
            let mut nonzero = None;
            let mut date_error = None;
            for i in 0..layer.end.checked_sub(layer.start).ok_or_else(invalid)? {
                let id = layer.id(i).and_then(Id::<H>::from_bytes).ok_or_else(invalid)?;
                let entry = layer.entry(i, self.corrected).ok_or_else(invalid)?;
                if !matches!(reader.read(&id, &mut buf), Ok(ObjectKind::Commit)) {
                    return Err(Error::invalid(format!(
                        "error: Could not read {id}\nfailed to parse commit {id} from object database for commit-graph"
                    )));
                }
                let commit = Commit::<H>::parse(&buf)?;
                if entry.tree != commit.tree {
                    return Err(Error::invalid(format!(
                        "root tree OID for commit {id} in commit-graph is {} != {}",
                        entry.tree, commit.tree
                    )));
                }
                // The timestamp shares a word with the topological level.
                // Check for mixed zero levels before reporting a bad date.
                if entry.time != commit.time && date_error.is_none() {
                    date_error = Some(Error::invalid(format!(
                        "commit date for commit {id} in commit-graph is {} != {}",
                        entry.time, commit.time
                    )));
                }
                if entry.generation == 0 {
                    zero = Some(id);
                } else {
                    nonzero = Some(id);
                }
                let mut expected = commit.parents();
                let mut maximum = 0;
                for pos in entry.parents() {
                    let base = self.layers.get(self.layers.partition_point(|l| l.end <= pos)).ok_or_else(invalid)?;
                    let local = pos.checked_sub(base.start).ok_or_else(invalid)?;
                    let parent = expected.next().ok_or_else(|| {
                        Error::invalid(format!("commit-graph parent list for commit {id} is too long"))
                    })?;
                    let actual = base.id(local).and_then(Id::<H>::from_bytes).ok_or_else(invalid)?;
                    if actual != parent {
                        if !store.contains(&actual)? {
                            return Err(Error::invalid(format!(
                                "error: Could not read {actual}\nfailed to parse commit {actual} from object database for commit-graph"
                            )));
                        }
                        return Err(Error::invalid(format!("commit-graph parent for {id} is {actual} != {parent}")));
                    }
                    let generation = match &base.bytes {
                        super::Image::Full(_) => {
                            let parent = base.parent_generation(local, self.corrected).ok_or_else(invalid)?;
                            if self.corrected { parent.date } else { u64::from(parent.level) }
                        }
                        super::Image::Paged(_) => base.entry(local, self.corrected).ok_or_else(invalid)?.generation,
                    };
                    maximum = maximum.max(generation);
                }
                if expected.next().is_some() {
                    return Err(Error::invalid(format!("commit-graph parent list for commit {id} terminates early")));
                }
                let saturated = !self.corrected && maximum == (1 << 30) - 1 && entry.generation == maximum;
                if entry.generation != 0 && !saturated && entry.generation <= maximum {
                    return Err(Error::invalid(format!(
                        "commit-graph generation for commit {id} is {} < {}",
                        entry.generation,
                        maximum.saturating_add(1)
                    )));
                }
            }
            if let (Some(a), Some(b)) = (zero, nonzero) {
                return Err(Error::invalid(format!(
                    "commit-graph has both zero and non-zero generations (e.g., commits '{a}' and '{b}')"
                )));
            }
            if let Some(err) = date_error {
                return Err(err);
            }
        }
        Ok(())
    }
}
