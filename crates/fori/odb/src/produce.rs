mod check;
pub use check::RepackReceipt;
mod families;
mod install;
mod loose_batch;
mod matches;
mod open;
pub use open::OpenPack;
pub(crate) mod output;
mod reuse;
mod runs;
mod work;
use crate::{ObjectStore, Reader, write::compress};
use fori_core::{Error, HashKind, Id, ObjectKind, Result, hash_object};
use matches::Seeds;
use output::{Finished, Output};
use std::collections::{HashMap, HashSet, VecDeque};
use std::io::Write;
use zlib_rs::Deflate;

#[derive(Default, Clone, Copy, Debug)]
pub struct PackStats<H: HashKind> {
    pub objects: usize,
    pub candidates: usize,
    pub deltas: usize,
    pub reused: usize,
    pub reused_deltas: usize,
    /// Verified source ranges, excluding entries rebuilt after a missing base.
    pub range_bytes: u64,
    pub bitmap_objects: usize,
    pub bitmap_deltas: usize,
    pub bitmap_packs: usize,
    /// Source checksum when exactly one pack was reused in full, including
    /// any OFS/REF conversions. `reused` and `reused_deltas` count just it.
    pub full_run: Option<Id<H>>,
}
impl<H: HashKind> PackStats<H> {
    fn record(&mut self, delta: bool, reused: bool) {
        self.deltas += usize::from(delta);
        self.reused += usize::from(reused);
        self.reused_deltas += usize::from(reused && delta);
    }
}

#[derive(Clone, Copy)]
enum Input<'a, H: HashKind> {
    Received(&'a crate::Verified<'a, H>, &'a std::collections::BTreeMap<Id<H>, ObjectKind>),
    Indexed(RepackInputs<'a, H>),
    Bitmap(&'a HashMap<Id<H>, Id<H>>),
}

/// Previous sources, recent loose bodies, and placement hints for a repack.
pub type RepackInputs<'a, H> =
    (&'a [&'a crate::PackIndex<H>], Option<&'a RepackBlobs<H>>, Option<&'a HashMap<Id<H>, u32>>);

/// Verified leaves from a recent-object walk. Only the producer can populate them.
#[derive(Default)]
pub struct RepackBlobs<H: HashKind>(Vec<(Id<H>, [u8; 24], u8)>);

impl<H: HashKind> RepackBlobs<H> {
    pub fn ids(&self) -> impl Iterator<Item = Id<H>> + '_ {
        self.0.iter().map(|row| row.0)
    }

    fn get(&self, id: &Id<H>) -> Option<&[u8]> {
        let row = self.0.get(self.0.binary_search_by_key(id, |row| row.0).ok()?)?;
        row.1.get(..usize::from(row.2))
    }
}

impl<H: HashKind> ObjectStore<H> {
    pub fn repack_blobs(&self, ids: impl Iterator<Item = Id<H>>) -> Result<RepackBlobs<H>> {
        let mut rows = Vec::new();
        let mut inflate = None;
        for id in ids.take(2048) {
            let path = crate::loose_path(&self.root, &id);
            let Ok(file) = std::fs::File::open(&path) else { continue };
            let mut body = [0; 24];
            let (kind, size) = crate::loose::decode_with(
                std::io::BufReader::new(file),
                &mut inflate,
                &path,
                &id,
                Some(&mut body.as_mut_slice()),
                false,
                |_, kind, size| Ok(kind == ObjectKind::Blob && size <= 24),
            )?;
            if kind == ObjectKind::Blob && size <= 24 {
                rows.push((id, body, size as u8));
            }
        }
        rows.sort_unstable_by_key(|row| row.0);
        Ok(RepackBlobs(rows))
    }
}

#[derive(Clone, Debug)]
pub struct PackOptions {
    pub window: usize,
    /// Per-worker retained delta bases, additionally capped by the producer.
    pub window_memory: usize,
    pub depth: usize,
    pub threads: usize,
    pub compression: i32,
    pub delta_base_offset: bool,
    pub reuse_deltas: bool,
    pub reuse_objects: bool,
    /// Keep the caller's enumeration order, even for already packed objects.
    pub preserve_order: bool,
    /// Reachability mask per raw object ID. Bit zero denotes the core island.
    pub islands: Option<std::sync::Arc<HashMap<Vec<u8>, u64>>>,
    /// Use the equivalent v3 header to give unchanged objects a distinct pack name.
    pub version_three: bool,
    pub thin: bool,
}
impl Default for PackOptions {
    fn default() -> Self {
        Self {
            window: 10,
            window_memory: 0,
            depth: 50,
            threads: 0,
            compression: -1,
            delta_base_offset: false,
            reuse_deltas: true,
            reuse_objects: true,
            preserve_order: false,
            islands: None,
            version_three: false,
            thin: false,
        }
    }
}
fn invalid() -> Error {
    Error::corrupt("invalid pack object range")
}

#[derive(Clone, Copy)]
struct Request<'a, H: HashKind> {
    id: Id<H>,
    kind: ObjectKind,
    size: u64,
    external: bool,
    data: Option<&'a [u8]>,
}
struct Prepared<H: HashKind> {
    data: Vec<u8>,
    reuse: Option<reuse::Reuse<H>>,
    whole: Vec<u8>,
    copied: bool,
}
fn deflate(z: &mut Deflate, data: &[u8], out: &mut Vec<u8>) -> Result<()> {
    z.reset();
    out.clear();
    if !data.is_empty() {
        compress(z, data, out)?;
    }
    compress(z, &[], out)
}
fn prepare<H: HashKind>(
    reader: &mut Reader<'_, H>,
    request: Request<'_, H>,
    options: &PackOptions,
    mut data: Vec<u8>,
) -> Result<Prepared<H>> {
    data.clear();
    let mut reuse = None;
    if let Some(bytes) = request.data {
        data.extend_from_slice(bytes);
    } else if !request.external {
        if reader.read_verified(&request.id, &mut data)? != request.kind || data.len() as u64 != request.size {
            return Err(invalid());
        }
        if options.reuse_objects {
            reuse = reader.store.reuse(&request.id)?;
        }
    }
    let copied = reuse.as_ref().is_some_and(|r| r.base.is_none());
    let whole = if copied { reuse.take().ok_or_else(invalid)?.compressed } else { Vec::new() };
    Ok(Prepared { data, reuse, whole, copied })
}
#[derive(Clone, Copy)]
struct Location {
    pos: Option<u64>,
    depth: usize,
}
struct Base<H: HashKind> {
    kind: ObjectKind,
    id: Id<H>,
    location: Location,
    size: usize,
    whole_cost: usize,
    data: Vec<u8>,
    seeds: Seeds,
}
impl<H: HashKind> Base<H> {
    fn bytes(&self) -> usize {
        self.size.max(self.data.capacity()) + self.seeds.bytes()
    }
}
struct Window<H: HashKind> {
    bases: VecDeque<Base<H>>,
    written: HashMap<Id<H>, Location>,
    bytes: usize,
    delta: Vec<u8>,
    winner: Vec<u8>,
    encoded: Vec<u8>,
    spare: Vec<u8>,
    z: Deflate,
}
impl<H: HashKind> Window<H> {
    fn new(opts: &PackOptions) -> Self {
        Self {
            bases: VecDeque::new(),
            written: HashMap::new(),
            bytes: 0,
            delta: Vec::new(),
            winner: Vec::new(),
            encoded: Vec::new(),
            spare: Vec::new(),
            z: Deflate::new(opts.compression, true, 15),
        }
    }
    fn append(
        &mut self,
        req: Request<'_, H>,
        ready: Prepared<H>,
        options: &PackOptions,
        out: &mut Output<H, impl Write>,
    ) -> Result<()> {
        self.append_with(req, ready, options, out, None)
    }
    fn append_with(
        &mut self,
        req: Request<'_, H>,
        ready: Prepared<H>,
        options: &PackOptions,
        out: &mut Output<H, impl Write>,
        mut reader: Option<&mut Reader<'_, H>>,
    ) -> Result<()> {
        let Prepared { data, reuse, mut whole, mut copied } = ready;
        let mut location = Location { pos: None, depth: 0 };
        let mut whole_cost = usize::MAX;
        if !req.external {
            let mut base = None;
            let mut size = data.len();
            let overhead = |loc: Location| if loc.pos.is_some() && options.delta_base_offset { 3 } else { H::LEN };
            // Delay whole-object compression until the delta search has
            // failed. OpenPack can also supply already compressed bytes.
            let mut best = if whole.is_empty() { usize::MAX } else { whole.len() };
            if options.reuse_deltas
                && options.islands.is_none()
                && let Some(old) = reuse
                && let Some(id) = old.base
                && let Some(&loc) = self.written.get(&id)
                && loc.depth < options.depth
            {
                let cost = old.compressed.len() + overhead(loc);
                if cost < best {
                    best = cost;
                    size = old.size;
                    whole = old.compressed;
                    copied = true;
                    base = Some((id, loc.pos));
                    location.depth = loc.depth + 1;
                }
            }
            if (50..=32 << 20).contains(&data.len()) {
                // Git's try_delta budgets the uncompressed instructions, not
                // just the compressed savings. This matters for thin packs:
                // a marginal win may force the receiver to add a whole base.
                let mut budget = (data.len() / 2).saturating_sub(H::LEN);
                let mut reference_depth = 1;
                let mut candidate = None;
                // Compare instruction lengths first, as in try_delta. Shrink
                // the search budget after each improvement and deflate just
                // the winning stream, not every match in the window.
                for other in self.bases.iter_mut().rev() {
                    let loc = other.location;
                    if other.kind != req.kind || loc.depth >= options.depth || data.len() < other.size / 32 {
                        continue;
                    }
                    if let Some(islands) = &options.islands {
                        let target = islands.get(req.id.as_bytes()).copied().unwrap_or_default();
                        let base = islands.get(other.id.as_bytes()).copied().unwrap_or_default();
                        if target & !base != 0 {
                            continue;
                        }
                    }
                    // Git's try_delta penalizes long chains. Widen the
                    // product because the configured depth can be huge.
                    let remaining = options.depth - loc.depth;
                    let reference = options.depth - (reference_depth - 1);
                    let limit =
                        ((budget as u128 * remaining as u128) / reference as u128).min(usize::MAX as u128) as usize;
                    if data.len().saturating_sub(other.size) >= limit {
                        continue;
                    }
                    // Preferred bases have no output entry. Inflate only
                    // on their first surviving comparison, never on arrival.
                    let before = other.bytes();
                    if other.data.is_empty() {
                        let reader = reader.as_deref_mut().ok_or_else(invalid)?;
                        if reader.read_verified(&other.id, &mut other.data)? != other.kind
                            || other.data.len() != other.size
                        {
                            return Err(invalid());
                        }
                    }
                    let matched = other.seeds.delta(&other.data, &data, &mut self.delta, limit);
                    self.bytes += other.bytes() - before;
                    if !matched || candidate.is_some() && self.delta.len() == budget && loc.depth + 1 >= reference_depth
                    {
                        continue;
                    }
                    budget = self.delta.len();
                    reference_depth = loc.depth + 1;
                    candidate = Some((other.id, loc, other.whole_cost));
                    std::mem::swap(&mut self.winner, &mut self.delta);
                }
                if let Some((id, loc, base_cost)) = candidate {
                    deflate(&mut self.z, &self.winner, &mut self.encoded)?;
                    let cost = self.encoded.len() + overhead(loc);
                    // On repetitive data a reference alone can cost more
                    // than the whole blob. Only try both encodings when
                    // the base's compressed size suggests that risk.
                    if whole.is_empty() && base_cost <= cost {
                        deflate(&mut self.z, &data, &mut whole)?;
                        best = whole.len();
                    }
                    if cost < best {
                        size = self.winner.len();
                        base = Some((id, loc.pos));
                        location.depth = loc.depth + 1;
                        std::mem::swap(&mut self.encoded, &mut whole);
                        copied = false;
                    }
                }
            }
            if whole.is_empty() {
                deflate(&mut self.z, &data, &mut self.encoded)?;
                std::mem::swap(&mut self.encoded, &mut whole);
            }
            let offset = out.pos;
            location.pos = Some(offset);
            out.entry(req.kind, base, size, &whole, options)?;
            out.encoded_row(req.id, offset, &whole);
            out.stats.record(base.is_some(), copied);
            if base.is_none() {
                whole_cost = whole.len();
            }
            // Keep a single compressed output buffer for the next entry,
            // not a high-water allocation from an oversized object.
            if !copied && whole.capacity() <= 1 << 20 {
                self.encoded = whole;
            }
        }
        if options.reuse_deltas && req.data.is_none() {
            self.written.insert(req.id, location);
        }
        if (50..=32 << 20).contains(&req.size) && options.window > 0 && location.depth < options.depth {
            let size = req.size as usize;
            let base = Base { kind: req.kind, id: req.id, location, size, whole_cost, data, seeds: Seeds::default() };
            self.bytes += base.bytes();
            self.bases.push_back(base);
        } else if reader.is_some() && data.capacity() <= 65536 {
            self.spare = data;
        }
        // Git keeps one candidate even above windowMemory; the hard cap still applies.
        while self.bases.len() > options.window
            || self.bytes > 64 << 20
            || (options.window_memory != 0 && self.bases.len() > 1 && self.bytes > options.window_memory)
        {
            let old = self.bases.pop_front().ok_or_else(invalid)?;
            self.bytes -= old.bytes();
            if reader.is_some() && old.data.capacity() <= 65536 {
                self.spare = old.data;
            }
        }
        Ok(())
    }
}

impl<H: HashKind> ObjectStore<H> {
    /// Test membership in one pack catalog snapshot, including alternates.
    /// For selection only: an index hit is not proof of a readable object.
    pub fn pack_membership(&self) -> Result<impl Fn(&Id<H>) -> Result<bool>> {
        let catalog = self.indexes(false)?;
        Ok(move |id: &Id<H>| {
            let installed = |path: &std::path::Path| !catalog.has_temporary || !crate::temporary_pack(path);
            if let Some((slot, _)) = catalog.preferred(id)?
                && catalog.indexes.get(slot).is_some_and(|index| installed(&index.path))
            {
                return Ok(true);
            }
            for index in catalog.iter() {
                if index.find(id)?.is_some() && installed(&index.path) {
                    return Ok(true);
                }
            }
            Ok(false)
        })
    }

    /// Pack exactly these IDs. External bases are never emitted.
    pub fn write_pack(&self, ids: &[Id<H>], bases: &[Id<H>], options: &PackOptions, out: impl Write) -> Result<Id<H>> {
        self.write_pack_stats(ids, bases, options, out).map(|(id, _)| id)
    }
    pub fn write_pack_stats(
        &self,
        ids: &[Id<H>],
        bases: &[Id<H>],
        options: &PackOptions,
        out: impl Write,
    ) -> Result<(Id<H>, PackStats<H>)> {
        self.write_named_pack_stats(ids, bases, &HashMap::new(), options, out)
    }
    /// Optional version-one path hashes group versions of a file without
    /// retaining its path. Missing hints have rank zero.
    pub fn write_named_pack_stats(
        &self,
        ids: &[Id<H>],
        bases: &[Id<H>],
        names: &HashMap<Id<H>, u32>,
        options: &PackOptions,
        out: impl Write,
    ) -> Result<(Id<H>, PackStats<H>)> {
        self.write_bitmap_pack_stats(ids, bases, names, options, out, None)
    }
    /// Restrict the first copy pass to selected IDs in their bitmap-owning packs.
    pub fn write_bitmap_pack_stats(
        &self,
        ids: &[Id<H>],
        bases: &[Id<H>],
        names: &HashMap<Id<H>, u32>,
        options: &PackOptions,
        out: impl Write,
        owners: Option<&HashMap<Id<H>, Id<H>>>,
    ) -> Result<(Id<H>, PackStats<H>)> {
        let mut out = out;
        let result = self.pack_ids(ids, bases, names, options, &mut out, owners.map(Input::Bitmap))?;
        Ok((result.checksum, result.stats))
    }
    fn pack_ids(
        &self,
        ids: &[Id<H>],
        bases: &[Id<H>],
        names: &HashMap<Id<H>, u32>,
        options: &PackOptions,
        out: &mut dyn Write,
        input: Option<Input<'_, H>>,
    ) -> Result<Finished<H>> {
        let (prior, blobs, hints) = match input {
            Some(Input::Indexed((packs, blobs, hints))) => (Some(packs), blobs, hints),
            Some(Input::Received(..)) => (Some([].as_slice()), None, None),
            _ => (None, None, None),
        };
        let names = hints.unwrap_or(names);
        let indexed = prior.is_some();
        if !(-1..=9).contains(&options.compression) {
            return Err(Error::invalid("invalid compression level"));
        }
        let select = indexed.then(|| fori_core::trace::region("fori-repack", "select"));
        let catalog = self.indexes(false)?;
        let reuse =
            options.islands.is_none() && !options.preserve_order && options.reuse_objects && options.reuse_deltas;
        if reuse
            && input.is_none()
            && let Some(index) = catalog.iter().next()
            && let Some(bytes) = runs::Source::ordered(index, ids)?
        {
            let mut out = Output::start(out, ids.len(), options.version_three)?;
            out.stats.reused = ids.len();
            out.stats.range_bytes = bytes.len() as u64;
            if ids.len() == index.count() {
                out.stats.full_run = Some(index.checksum());
            }
            out.send(&bytes)?;
            return out.finish();
        }
        // Keep a pointer per selection bucket, not a second copy of
        // every name. The caller holds the input slice until we finish.
        let mut wanted: HashSet<_> = ids.iter().collect();
        let count = wanted.len();
        if let Some(Input::Received(_, selected)) = input {
            for id in selected.keys() {
                if !wanted.remove(id) {
                    return Err(invalid());
                }
            }
        }
        let mut sources = Vec::new();
        if reuse && let Some(Input::Bitmap(owners)) = input {
            let mut groups = HashMap::<_, HashSet<_>>::new();
            for id in ids {
                if let Some(pack) = owners.get(id) {
                    groups.entry(pack).or_default().insert(id);
                }
            }
            for index in catalog.iter() {
                if let Some(mut group) = groups.remove(&index.checksum())
                    && let Some(source) = runs::Source::select(index, &mut group, None)?
                {
                    source.remove_selected(&mut wanted)?;
                    sources.push(source);
                }
            }
        }
        let bitmap_runs = sources.len();
        if reuse && !wanted.is_empty() {
            // Reuse the exact index from the retirement check when it is
            // still in the catalog. Source::copy checks the pinned file.
            let checked: HashMap<_, _> = prior.unwrap_or_default().iter().map(|&idx| (&idx.path, idx)).collect();
            let mut indexes = catalog.iter().collect::<Vec<_>>();
            // A fixed thin pack appends a whole copy of an older base.
            // Select the original first so its own delta remains reusable.
            if input.is_none() && indexes.len() > 1 && options.depth > 0 {
                indexes.sort_by_cached_key(|index| index.path.metadata().and_then(|m| m.modified()).ok());
            }
            for index in indexes {
                if wanted.is_empty() {
                    break;
                }
                let index =
                    checked.get(&index.path).copied().filter(|p| p.checksum() == index.checksum()).unwrap_or(index);
                let depth = (indexed && options.delta_base_offset).then_some(options.depth);
                if let Some(source) = runs::Source::select(index, &mut wanted, depth)? {
                    sources.push(source);
                }
            }
        }
        // A tentative walk can only defer the source proof to a complete
        // copy of that exact catalog. Check gaps, missing sources, depth
        // cuts and header conversions independently before writing.
        for &index in prior.unwrap_or_default() {
            if index.repack.get().is_some()
                && !index.repack_source_checked()
                && !sources.iter().any(|source| source.checks(index))
            {
                index.verify_repack_source()?;
            }
        }
        // A wholly reusable selection needs neither a decompression
        // window nor another lookup of each ID in the wanted set.
        let mut reader = None;
        let mut header = |id: &Id<H>| reader.get_or_insert_with(|| self.reader()).header(id);
        // Keep tiny verified bodies from the loose header pass, bounded across the whole repack.
        let remaining = wanted.len().saturating_sub(blobs.map_or(0, |b| b.0.len()));
        let prefetched = if indexed && remaining >= 256 && catalog.iter().next().is_none() {
            let mut loose: Vec<_> = ids
                .iter()
                .copied()
                .filter(|id| wanted.contains(id) && blobs.is_none_or(|b| b.get(id).is_none()))
                .collect();
            loose.sort_unstable();
            loose_batch::read(&self.root, loose, options.threads)?
        } else {
            Vec::new()
        };
        let mut arena =
            vec![0u8; if indexed && prefetched.is_empty() { remaining.saturating_mul(32).min(128 * 1024) } else { 0 }];
        let mut space = arena.as_mut_slice();
        let mut inflate = None;
        let mut plan = Vec::new();
        let mut tips = Vec::new();
        for &id in ids {
            if wanted.is_empty() {
                break;
            }
            if wanted.remove(&id) {
                let mut data = blobs.and_then(|b| b.get(&id));
                let (kind, size) = if let Some(body) = data {
                    (ObjectKind::Blob, body.len() as u64)
                } else if let Ok(slot) = prefetched.binary_search_by_key(&id, |row| row.0)
                    && let Some((kind, size, body)) = &prefetched[slot].1
                {
                    data = body.as_deref();
                    (*kind, *size)
                } else if !space.is_empty()
                    && let path = crate::loose_path(&self.root, &id)
                    && let Ok(file) = std::fs::File::open(&path)
                {
                    let limit = space.len().min(128) as u64;
                    let info = crate::loose::decode_with(
                        std::io::BufReader::new(file),
                        &mut inflate,
                        &path,
                        &id,
                        Some(&mut &mut *space),
                        false,
                        |_, _, size| Ok(size <= limit),
                    )?;
                    if info.1 <= limit {
                        let (body, rest) = space.split_at_mut(info.1 as usize);
                        data = Some(&*body);
                        space = rest;
                    }
                    info
                } else {
                    header(&id)?
                };
                let req = Request { id, kind, size, external: false, data };
                if !sources.is_empty() && matches!(kind, ObjectKind::Commit | ObjectKind::Tag) {
                    tips.push(req);
                } else {
                    plan.push(req);
                }
            }
        }
        // Don't keep the full selection table live alongside destination
        // rows, offsets, and compression windows.
        drop(wanted);
        if indexed && count != ids.len() {
            return Err(Error::invalid("duplicate object in repack"));
        }
        drop(select);
        let _copy = indexed.then(|| fori_core::trace::region("fori-repack", "copy"));
        let mut out = Output::start(out, count, options.version_three)?;
        if indexed {
            out.rows = Some(Vec::with_capacity(count));
        }
        // Runs already took the reusable v2 entries and their families.
        // Don't fetch rejected deltas a second time. An indexed fallback
        // must always encode its checked body, not copy from a new source.
        let mut resolved = options.clone();
        if indexed || reuse {
            resolved.reuse_objects = false;
            resolved.reuse_deltas = false;
        }
        if let Some(Input::Received(source, selected)) = input
            && !selected.is_empty()
        {
            // Re-encode each endpoint whole: its delta base need not be selected.
            let mut z = Deflate::new(options.compression, true, 15);
            let mut compressed = Vec::new();
            source.visit_selected(selected, |id, kind, data| {
                deflate(&mut z, data, &mut compressed)?;
                let offset = out.pos;
                out.entry(kind, None, data.len(), &compressed, options)?;
                out.encoded_row(id, offset, &compressed);
                out.stats.record(false, false);
                Ok(())
            })?;
        }
        let mut fallback = families::Fallbacks::default();
        if !tips.is_empty() {
            // Keep fresh history at the front. A whole run can move as a
            // unit without changing its internal OFS distances.
            self.produce(tips, names, &fallback.families, &resolved, &mut out)?;
        }
        if !sources.is_empty() {
            let mut buf = runs::buffer(&sources);
            let single = sources.len() == 1;
            let mut earlier = (!single && input.is_none() && options.depth > 0).then(HashMap::new);
            for (i, source) in sources.into_iter().enumerate() {
                let before = out.stats;
                source.copy(options, &mut out, &mut fallback, &mut buf, earlier.as_mut())?;
                if i < bitmap_runs && out.stats.reused > before.reused {
                    out.stats.bitmap_objects += out.stats.reused - before.reused;
                    out.stats.bitmap_deltas += out.stats.reused_deltas - before.reused_deltas;
                    out.stats.bitmap_packs += 1;
                }
                if single && fallback.roots.is_empty() {
                    out.stats.full_run = source.full_run();
                }
            }
            for id in fallback.roots {
                let (kind, size) = header(&id)?;
                plan.push(Request { id, kind, size, external: false, data: None });
            }
        }
        if prior.unwrap_or_default().iter().any(|index| index.repack.get().is_some() && !index.repack_source_checked())
        {
            return Err(Error::corrupt("unchecked repack source"));
        }
        if plan.is_empty() {
            return out.finish();
        }
        if options.thin && options.window != 0 && options.depth != 0 && !bases.is_empty() {
            // Preferred bases come from the trees on the other side of the
            // boundary, never from excluded commits or tags. Don't inflate
            // excluded blobs when every requested blob was already copied.
            let need = |kind| plan.iter().any(|r| r.kind == kind && r.size >= 50);
            let (trees, blobs) = (need(ObjectKind::Tree), need(ObjectKind::Blob));
            if trees || blobs {
                let mut seen: HashSet<_> = ids.iter().copied().collect();
                for &id in bases {
                    if !seen.insert(id) {
                        continue;
                    }
                    let (kind, size) = header(&id)?;
                    if (50..=32 << 20).contains(&size)
                        && (trees && kind == ObjectKind::Tree || blobs && kind == ObjectKind::Blob)
                    {
                        plan.push(Request { id, kind, size, external: true, data: None });
                    }
                }
            }
        }
        self.produce(plan, names, &fallback.families, &resolved, &mut out)?;
        out.finish()
    }
    /// Pack unstored data without publishing any loose objects.
    pub fn pack_new(&self, objects: &[(ObjectKind, &[u8])], options: &PackOptions, out: impl Write) -> Result<Id<H>> {
        let mut seen = HashSet::new();
        let mut plan = Vec::new();
        for &(kind, data) in objects {
            let id = hash_object(kind, data)?;
            if seen.insert(id) {
                plan.push(Request { id, kind, size: data.len() as u64, external: false, data: Some(data) });
            }
        }
        if !(-1..=9).contains(&options.compression) {
            return Err(Error::invalid("invalid compression level"));
        }
        drop(seen);
        let mut writer = out;
        let mut out = Output::start(&mut writer as &mut dyn Write, plan.len(), options.version_three)?;
        self.produce(plan, &HashMap::new(), &HashMap::new(), options, &mut out)?;
        Ok(out.finish()?.checksum)
    }
    fn produce(
        &self,
        mut plan: Vec<Request<'_, H>>,
        names: &HashMap<Id<H>, u32>,
        families: &HashMap<Id<H>, families::Family<H>>,
        options: &PackOptions,
        out: &mut Output<H, impl Write>,
    ) -> Result<()> {
        if options.window != 0 && options.depth != 0 {
            out.stats.candidates += plan.iter().filter(|r| !r.external && r.size >= 50).count();
        }
        if options.preserve_order {
            // External bases feed the window but have no output position.
            if let Some(first) = plan.iter().position(|r| r.external) {
                plan.rotate_left(first);
            }
        } else {
            // The stable tie-break is enumeration order (newest first).
            // Process independent type layers in write order, so commits
            // precede trees and blobs even when the walk interleaves them.
            use std::cmp::Reverse;
            let layer = |kind| match kind {
                ObjectKind::Commit => 0,
                ObjectKind::Tag => 1,
                ObjectKind::Tree => 2,
                ObjectKind::Blob => 3,
            };
            if let Some(islands) = &options.islands {
                plan.sort_by_cached_key(|r| {
                    let mask = islands.get(r.id.as_bytes()).copied().unwrap_or_default();
                    (Reverse(mask & 1), layer(r.kind), Reverse(mask.count_ones()), Reverse(r.size))
                });
            } else if names.is_empty() {
                plan.sort_by_key(|r| (layer(r.kind), !r.external, Reverse(r.size)));
            } else {
                plan.sort_by_cached_key(|r| {
                    let hash = names.get(&r.id).copied().unwrap_or_default();
                    (layer(r.kind), Reverse(hash), !r.external, Reverse(r.size))
                });
            }
        }
        work::write(self, &plan, names, families, options, out)
    }
}
