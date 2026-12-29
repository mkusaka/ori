mod install;
mod matches;
mod open;
pub use open::OpenPack;
pub(crate) mod output;
mod reuse;
mod runs;
use crate::{ObjectStore, Reader, write::compress};
use fori_core::{Error, HashKind, Id, ObjectKind, Result, hash_object};
use matches::Seeds;
use output::{Finished, Output};
use std::collections::{HashMap, HashSet, VecDeque};
use std::io::Write;
use zlib_rs::Deflate;

#[derive(Default, Clone, Copy, Debug)]
pub struct PackStats {
    pub objects: usize,
    pub candidates: usize,
    pub deltas: usize,
    pub reused: usize,
    pub reused_deltas: usize,
}
impl PackStats {
    fn record(&mut self, delta: bool, reused: bool) {
        self.deltas += usize::from(delta);
        self.reused += usize::from(reused);
        self.reused_deltas += usize::from(reused && delta);
    }
}

#[derive(Clone, Debug)]
pub struct PackOptions {
    pub window: usize,
    pub depth: usize,
    pub threads: usize,
    pub compression: i32,
    pub delta_base_offset: bool,
    pub reuse_deltas: bool,
    pub reuse_objects: bool,
    /// Keep the caller's enumeration order, even for already packed objects.
    pub preserve_order: bool,
    pub thin: bool,
}
impl Default for PackOptions {
    fn default() -> Self {
        Self {
            window: 10,
            depth: 50,
            threads: 0,
            compression: -1,
            delta_base_offset: false,
            reuse_deltas: true,
            reuse_objects: true,
            preserve_order: false,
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
    z: &mut Deflate,
) -> Result<Prepared<H>> {
    let mut data = Vec::new();
    let mut reuse = None;
    if let Some(bytes) = request.data {
        data.extend_from_slice(bytes);
    } else {
        if reader.read(&request.id, &mut data)? != request.kind || data.len() as u64 != request.size {
            return Err(invalid());
        }
        if !request.external && options.reuse_objects {
            reuse = reader.store.reuse(&request.id)?;
        }
    }
    let mut whole = Vec::new();
    let copied = reuse.as_ref().is_some_and(|r| r.base.is_none());
    if !request.external {
        if copied {
            whole = reuse.take().ok_or_else(invalid)?.compressed;
        } else {
            deflate(z, &data, &mut whole)?;
        }
    }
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
    data: Vec<u8>,
    seeds: Seeds,
}
struct Window<H: HashKind> {
    bases: VecDeque<Base<H>>,
    written: HashMap<Id<H>, Location>,
    bytes: usize,
    delta: Vec<u8>,
    winner: Vec<u8>,
    encoded: Vec<u8>,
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
        let Prepared { data, reuse, mut whole, mut copied } = ready;
        let mut location = Location { pos: None, depth: 0 };
        if !req.external {
            let mut base = None;
            let mut size = data.len();
            let overhead = |loc: Location| if loc.pos.is_some() && options.delta_base_offset { 3 } else { H::LEN };
            let mut best = whole.len();
            if options.reuse_deltas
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
                let mut limit = (data.len() / 2).saturating_sub(H::LEN);
                let mut candidate = None;
                // Compare instruction lengths first, as in try_delta. Shrink
                // the search budget after each improvement and deflate just
                // the winning stream, not every match in the window.
                for other in self.bases.iter_mut().rev() {
                    let loc = other.location;
                    if other.kind != req.kind
                        || loc.depth >= options.depth
                        || other.data.len() > data.len().saturating_mul(4)
                        || data.len() > other.data.len().saturating_mul(4)
                    {
                        continue;
                    }
                    if data.len().saturating_sub(other.data.len()) >= limit
                        || !other.seeds.delta(&other.data, &data, &mut self.delta, limit)
                    {
                        continue;
                    }
                    limit = self.delta.len().saturating_sub(1);
                    candidate = Some((other.id, loc));
                    std::mem::swap(&mut self.winner, &mut self.delta);
                }
                if let Some((id, loc)) = candidate {
                    deflate(&mut self.z, &self.winner, &mut self.encoded)?;
                    let cost = self.encoded.len() + overhead(loc);
                    if cost < best {
                        size = self.winner.len();
                        base = Some((id, loc.pos));
                        location.depth = loc.depth + 1;
                        std::mem::swap(&mut self.encoded, &mut whole);
                        copied = false;
                    }
                }
            }
            let offset = out.pos;
            if out.rows.is_some() && hash_object(req.kind, &data)? != req.id {
                return Err(Error::corrupt("object ID mismatch during repack"));
            }
            location.pos = Some(offset);
            out.entry(req.kind, base, size, &whole, options)?;
            out.encoded_row(req.id, offset, &whole);
            out.stats.record(base.is_some(), copied);
        }
        if options.reuse_deltas {
            self.written.insert(req.id, location);
        }
        if (50..=32 << 20).contains(&data.len()) && options.window > 0 && location.depth < options.depth {
            self.bytes += data.len();
            self.bases.push_back(Base { kind: req.kind, id: req.id, location, data, seeds: Seeds::default() });
            while self.bases.len() > options.window || self.bytes > 64 << 20 {
                let old = self.bases.pop_front().ok_or_else(invalid)?;
                self.bytes -= old.data.len();
            }
        }
        Ok(())
    }
}

impl<H: HashKind> ObjectStore<H> {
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
    ) -> Result<(Id<H>, PackStats)> {
        let result = self.pack_ids(ids, bases, options, out, None)?;
        Ok((result.checksum, result.stats))
    }
    fn pack_ids(
        &self,
        ids: &[Id<H>],
        bases: &[Id<H>],
        options: &PackOptions,
        out: impl Write,
        prior: Option<&[&crate::PackIndex<H>]>,
    ) -> Result<Finished<H>> {
        let indexed = prior.is_some();
        if !(-1..=9).contains(&options.compression) {
            return Err(Error::invalid("invalid compression level"));
        }
        let mut wanted: HashSet<_> = ids.iter().copied().collect();
        let count = wanted.len();
        let catalog = self.indexes(false)?;
        let mut sources = Vec::new();
        if !options.preserve_order && options.reuse_objects && options.reuse_deltas {
            // Reuse the exact index from the retirement check when it is
            // still in the catalog. Source::copy checks the pinned file.
            let checked: HashMap<_, _> = prior.unwrap_or_default().iter().map(|&idx| (&idx.path, idx)).collect();
            for index in catalog.iter() {
                if wanted.is_empty() {
                    break;
                }
                let index =
                    checked.get(&index.path).copied().filter(|p| p.checksum() == index.checksum()).unwrap_or(index);
                if let Some(source) = runs::Source::select(index, &mut wanted)? {
                    sources.push(source);
                }
            }
        }
        let mut reader = self.reader();
        let mut plan = Vec::new();
        for &id in ids {
            if wanted.remove(&id) {
                let (kind, size) = reader.header(&id)?;
                plan.push(Request { id, kind, size, external: false, data: None });
            }
        }
        if indexed && count != ids.len() {
            return Err(Error::invalid("duplicate object in repack"));
        }
        let mut out = Output::start(out, count)?;
        if indexed {
            out.rows = Some(Vec::with_capacity(count));
        }
        if !sources.is_empty() {
            let mut buf = runs::buffer();
            let mut fallback = Vec::new();
            for source in sources {
                source.copy(options, &mut out, &mut fallback, &mut buf)?;
            }
            for id in fallback {
                let (kind, size) = reader.header(&id)?;
                plan.push(Request { id, kind, size, external: false, data: None });
            }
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
                wanted.extend(ids.iter().copied());
                for &id in bases {
                    if !wanted.insert(id) {
                        continue;
                    }
                    let (kind, size) = reader.header(&id)?;
                    if (50..=32 << 20).contains(&size)
                        && (trees && kind == ObjectKind::Tree || blobs && kind == ObjectKind::Blob)
                    {
                        plan.push(Request { id, kind, size, external: true, data: None });
                    }
                }
            }
        }
        // Only runs come from verified, pinned repack sources. A fallback
        // was resolved by ID, possibly using another pack after a refresh.
        // Re-encode that checked body rather than copying from that pack.
        let mut resolved = options.clone();
        if indexed {
            resolved.reuse_objects = false;
            resolved.reuse_deltas = false;
        }
        self.produce(plan, &resolved, out)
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
        let out = Output::start(out, plan.len())?;
        self.produce(plan, options, out).map(|result| result.checksum)
    }
    fn produce(
        &self,
        mut plan: Vec<Request<'_, H>>,
        options: &PackOptions,
        mut out: Output<H, impl Write>,
    ) -> Result<Finished<H>> {
        if options.window != 0 && options.depth != 0 {
            out.stats.candidates = plan.iter().filter(|r| !r.external && r.size >= 50).count();
        }
        if options.preserve_order {
            // External bases feed the window but have no output position.
            if let Some(first) = plan.iter().position(|r| r.external) {
                plan.rotate_left(first);
            }
        } else {
            // Let a preferred base precede slightly larger descendants in the same window.
            plan.sort_by_key(|r| {
                let rank = if r.external { r.size.saturating_add(r.size / 4) } else { r.size };
                (r.kind, std::cmp::Reverse(rank), !r.external)
            });
        }
        let mut window = Window::new(options);
        let workers = fori_core::threads(plan.len() / 128).min(if options.threads == 0 { 4 } else { options.threads });
        let mut reader = self.reader();
        let mut z = Deflate::new(options.compression, true, 15);
        let mut rest = plan.as_slice();
        while !rest.is_empty() {
            let mut bytes = 0u64;
            let count = rest
                .iter()
                .take(256)
                .take_while(|r| {
                    bytes = bytes.saturating_add(r.size);
                    bytes <= 8 << 20
                })
                .count()
                .max(1);
            let (page, next) = rest.split_at(count);
            rest = next;
            if workers <= 1 || count < 32 {
                for &req in page {
                    window.append(req, prepare(&mut reader, req, options, &mut z)?, options, &mut out)?;
                }
            } else {
                let parts = std::thread::scope(|scope| {
                    let mut jobs = Vec::new();
                    for chunk in page.chunks(count.div_ceil(workers)) {
                        let job = std::thread::Builder::new()
                            .spawn_scoped(scope, move || {
                                let mut reader = self.reader();
                                let mut z = Deflate::new(options.compression, true, 15);
                                chunk
                                    .iter()
                                    .map(|&r| prepare(&mut reader, r, options, &mut z))
                                    .collect::<Result<Vec<_>>>()
                            })
                            .map_err(|e| Error::io("start compressor", "pack", e))?;
                        jobs.push(job);
                    }
                    jobs.into_iter().map(|job| job.join().map_err(|_| invalid())?).collect::<Result<Vec<_>>>()
                })?;
                for (&req, ready) in page.iter().zip(parts.into_iter().flatten()) {
                    window.append(req, ready, options, &mut out)?;
                }
            }
        }
        out.finish()
    }
}
