use super::{
    ObjectStore, delta,
    loose::Decoder,
    pack::{self, Entry, Region},
};
use crate::DraftWriter;
use fori_core::{Error, HashKind, Id, ObjectDigest, ObjectHasher, ObjectKind, Result, hash_object};
use std::collections::{HashMap, VecDeque};
use std::fs::File;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

mod existing;
mod flight;
mod fsck;
mod stages;
mod stats;
pub use fsck::{Fsck, FsckScope, Inspection};
pub use stages::{Received, Verified, VerifiedIds};
pub use stats::PackStat;
#[cfg(test)]
mod mutations;
mod publish;
pub use publish::{KeepGuard, discard_pack_draft};
pub(crate) use publish::{Row, build_sidecars, install_index_files, install_rows};
pub(crate) use thin::seal;
mod thin;
mod wave;

/// Answers links that are not satisfied inside a received pack.
pub trait Connectivity<H: HashKind> {
    fn check(&mut self, id: &Id<H>, expected: ObjectKind) -> Result<()>;

    /// Observe a resolved pack member during link verification. Blobs have no edges.
    fn received(&mut self, _id: Id<H>, _kind: ObjectKind, _body: Option<&[u8]>) {}
    /// An internal promisor edge eligible for a separate local copy, not an external dependency.
    fn local_link(&mut self, _id: &Id<H>) {}

    /// Omit a cut commit's parents from promisor probe order. External
    /// connectivity remains the responsibility of check_parent.
    fn shallow_cut(&self, _commit: &Id<H>) -> bool {
        false
    }

    /// A shallow boundary may omit parents, never the tree or a tag target.
    fn check_parent(&mut self, _commit: &Id<H>, parent: &Id<H>) -> Result<()> {
        self.check(parent, ObjectKind::Commit)
    }
}
impl<H: HashKind> Connectivity<H> for &ObjectStore<H> {
    fn check(&mut self, id: &Id<H>, expected: ObjectKind) -> Result<()> {
        if self.with_reader(|reader| reader.stored_header(id))?.0 != expected {
            return Err(Error::corrupt("wrong object type in pack link"));
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Debug)]
pub enum ReceivePhase {
    Receiving,
    Indexing,
    Resolving,
}

pub type ReceiveProgress = fn(ReceivePhase, u64, u64, bool);

struct Progress {
    report: ReceiveProgress,
    phase: ReceivePhase,
    total: u64,
    done: u64,
    shown: Option<u64>,
}

impl Progress {
    fn new(report: ReceiveProgress, phase: ReceivePhase, total: u64) -> Option<Self> {
        (total != 0).then_some(Self { report, phase, total, done: 0, shown: None })
    }

    fn update(&mut self, done: u64) {
        self.done = done;
        let percent = done * 100 / self.total;
        if self.shown.replace(percent) != Some(percent) {
            (self.report)(self.phase, done, self.total, false);
        }
    }

    fn finish(self) {
        (self.report)(self.phase, self.done, self.total, true);
    }
}

#[derive(Default, Clone, Debug)]
pub struct ReceiveOptions {
    /// Retain small bodies for a planned loose installation.
    pub retain_loose: bool,
    pub fix_thin: bool,
    pub pipe: bool,
    pub compression: Option<i32>,
    pub strict: bool,
    pub fsck_objects: bool,
    pub fsck: Fsck,
    pub keep: Option<Vec<u8>>,
    /// Only a user's persistent --keep may mark an existing pack. An
    /// internal pin could make a concurrent repack skip its replacement.
    pub explicit_keep: bool,
    /// Direct index-pack creates keep and promisor markers with mode 0600.
    pub private_markers: bool,
    /// Raw marker contents. Only blobs may be absent unless the caller's
    /// connectivity policy explicitly accepts further missing links.
    pub promisor: Option<Vec<u8>>,
    pub output: Option<PathBuf>,
    pub pack_path: Option<PathBuf>,
    /// Content-addressed pack-objects output may adopt an identical file.
    /// Explicit names supplied to index-pack remain exclusive.
    pub adopt_identical: bool,
    /// Bound the original pack, not the bases appended to a thin pack.
    pub max_input_size: u64,
    pub no_reverse_index: bool,
    pub index_v1: bool,
    /// Largest pack offset encoded inline; bit 31 is reserved for indirection.
    pub index_offset_limit: Option<u32>,
    pub fsync_method: fori_core::FsyncMethod,
    pub fsync_pack: bool,
    pub fsync_index: bool,
    /// A repack may retire source copies after adopting an existing output.
    pub fsync_adopted: bool,
    pub workers: Option<usize>,
    /// Optional observer of bytes parsed and deltas resolved; never publishes objects.
    pub progress: Option<ReceiveProgress>,
}
pub struct ReceivedPack<H: HashKind> {
    pub checksum: Id<H>,
    pub count: u32,
    pub kept: bool,
    pub guard: Option<KeepGuard>,
    pub tail: Vec<u8>,
    promisor: Option<crate::index::PackStamp>,
}
impl<H: HashKind> ReceivedPack<H> {
    /// Retirement requires our original pin and marker, not just their pathnames.
    pub fn protected_promisor(&self, pack: &std::path::Path) -> bool {
        self.guard.as_ref().is_some_and(KeepGuard::current)
            && self.promisor.as_ref().is_some_and(|stamp| {
                std::fs::symlink_metadata(pack.with_extension("promisor")).is_ok_and(|m| *stamp == m.into())
            })
    }
}
impl ReceiveOptions {
    pub(crate) fn inline_limit(&self) -> u64 {
        u64::from(self.index_offset_limit.unwrap_or(u32::MAX).min(0x7fff_ffff))
    }
}

fn invalid() -> Error {
    Error::corrupt("invalid incoming pack")
}
fn io_error(e: io::Error) -> Error {
    Error::io("receive pack", "pack", e)
}

// Only bytes consumed by the inflater belong in the current entry's CRC.
struct Incoming<H: HashKind, R, W: Write> {
    input: BufReader<R>,
    file: DraftWriter<W>,
    hash: H::Object,
    crc: crc32fast::Hasher,
    pos: u64,
    error: Option<io::Error>,
}
impl<H: HashKind, R: Read, W: Write> Read for Incoming<H, R, W> {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        let n = self.fill_buf()?.read(out)?;
        self.consume(n);
        Ok(n)
    }
}
impl<H: HashKind, R: Read, W: Write> BufRead for Incoming<H, R, W> {
    fn fill_buf(&mut self) -> io::Result<&[u8]> {
        if let Some(e) = self.error.take() {
            return Err(e);
        }
        self.input.fill_buf()
    }
    fn consume(&mut self, n: usize) {
        let Some(bytes) = self.input.buffer().get(..n) else {
            self.error = Some(io::ErrorKind::UnexpectedEof.into());
            return;
        };
        if let Err(e) = self.file.write_all(bytes) {
            self.error = Some(e);
            return;
        }
        self.crc.update(bytes);
        self.hash.update(bytes);
        self.pos = self.pos.saturating_add(n as u64);
        self.input.consume(n);
    }
}
struct Item<H: HashKind> {
    offset: u64,
    start: u64,
    end: u64,
    size: u64,
    /// Scheduling estimate only. Never reserve memory from a delta header.
    work: u64,
    crc: u32,
    entry: Entry<H>,
    resolved: Option<(Id<H>, ObjectKind)>,
    redundant: bool,
}
// One writer per wire position: either the scanner or the delta worker.
const LOOSE_BODY: usize = 4096;
type LooseBodies = Option<Arc<[std::sync::OnceLock<Vec<u8>>]>>;

struct Batch<H: HashKind> {
    loose: LooseBodies,
    tail: Vec<u8>,
    items: Vec<Item<H>>,
    checksum: Id<H>,
}
fn scan<H: HashKind>(input: impl Read, temp: impl Write, pipe: bool) -> Result<Batch<H>> {
    scan_pages(input, temp, pipe, None, false, None)
}
fn scan_pages<H: HashKind>(
    input: impl Read,
    temp: impl Write,
    pipe: bool,
    mut flight: Option<&mut flight::Producer<'_, H>>,
    retain_loose: bool,
    progress: Option<(ReceiveProgress, ReceivePhase)>,
) -> Result<Batch<H>> {
    let mut stream = Incoming::<H, _, _> {
        input: BufReader::with_capacity(65536, input),
        file: DraftWriter::with_capacity(65536, temp),
        hash: H::Object::default(),
        crc: crc32fast::Hasher::new(),
        pos: 0,
        error: None,
    };
    let mut header = [0; 12];
    stream.read_exact(&mut header).map_err(io_error)?;
    let [a, b, c, d, e, f, g, h, i, j, k, l] = header;
    if [a, b, c, d] != *b"PACK" || !matches!(u32::from_be_bytes([e, f, g, h]), 2 | 3) {
        return Err(invalid());
    }
    let mut items = Vec::new();
    let mut buf = vec![0; 32768];
    let mut state = None;
    let count = u32::from_be_bytes([i, j, k, l]);
    let mut progress = progress.and_then(|(report, phase)| Progress::new(report, phase, u64::from(count)));
    // Positions stay in wire order even when the resolver drains a page.
    let loose: LooseBodies = (retain_loose && count <= 100).then(|| (0..count).map(|_| Default::default()).collect());
    let mut page_start = stream.pos;
    let mut deltas = false;
    // Register long whole-object prefixes during receipt, not at the first delta or EOF.
    let overlap = count >= 256 && flight.as_ref().is_some_and(|sender| sender.workers > 1);
    for remaining in (0..count).rev() {
        stream.crc.reset();
        let offset = stream.pos;
        let (entry, size) = pack::header(&mut stream, offset)?;
        let start = stream.pos;
        let mut hash = match entry {
            Entry::Whole(kind) => Some((ObjectHasher::<H>::new(kind, size), kind)),
            _ => None,
        };
        let mut decoder = match state.take() {
            Some(z) => Decoder::reuse(&mut stream, z),
            None => Decoder::new(&mut stream),
        };
        let mut body =
            (loose.is_some() && hash.is_some() && size <= LOOSE_BODY as u64).then(|| Vec::with_capacity(size as usize));
        let mut left = size;
        let mut work = size;
        loop {
            let n = decoder.read(&mut buf).map_err(io_error)?;
            if n == 0 {
                break;
            }
            if hash.is_none() && left == size {
                work = delta::sizes(&mut &buf[..n])
                    .map_or(u64::MAX, |(base, result)| base.saturating_add(size).saturating_add(result));
            }
            left = left.checked_sub(n as u64).ok_or_else(invalid)?;
            if let Some((h, _)) = &mut hash {
                h.update(&buf[..n]);
                if let Some(bytes) = &mut body {
                    bytes.extend_from_slice(&buf[..n]);
                }
            }
        }
        state = Some(decoder.state());
        // The last consume can fail without another fill_buf before handoff.
        if let Some(e) = stream.error.take() {
            return Err(io_error(e));
        }
        if left != 0 {
            return Err(invalid());
        }
        let resolved = match hash {
            Some((h, kind)) => Some((h.finish()?, kind)),
            None => None,
        };
        if let (Some(slots), Some(body)) = (&loose, body) {
            slots.get((count - remaining - 1) as usize).ok_or_else(invalid)?.set(body).map_err(|_| invalid())?;
        }
        deltas |= resolved.is_none();
        items.push(Item {
            offset,
            start,
            end: stream.pos,
            size,
            work,
            crc: std::mem::take(&mut stream.crc).finalize(),
            entry,
            resolved,
            redundant: false,
        });
        if let Some(progress) = &mut progress {
            progress.update(u64::from(count - remaining));
        }
        // A positional read by the resolver must never race the buffered
        // writer. Only hand off complete records from a flushed prefix.
        if (deltas || overlap)
            && let Some(sender) = flight.as_deref_mut()
            && if remaining == 0 {
                // With no worker yet, the verifier can resolve this page in place.
                sender.started()
            } else {
                items.len() >= 128 || stream.pos.saturating_sub(page_start) >= 128 * 1024
            }
        {
            if deltas {
                stream.file.flush().map_err(io_error)?;
            }
            sender.send(std::mem::take(&mut items), &loose)?;
            page_start = stream.pos;
        }
    }
    if let Some(progress) = progress {
        progress.finish();
    }
    let checksum = stream.hash.finish()?;
    let mut trailer = H::Bytes::default();
    stream.input.read_exact(trailer.as_mut()).map_err(io_error)?;
    if checksum.as_bytes() != trailer.as_ref() || (!pipe && !stream.input.fill_buf().map_err(io_error)?.is_empty()) {
        return Err(invalid());
    }
    stream.file.write_all(checksum.as_bytes()).map_err(io_error)?;
    stream.file.flush().map_err(io_error)?;
    Ok(Batch { items, checksum, loose, tail: stream.input.buffer().to_vec() })
}

#[derive(Default)]
struct Bases {
    queue: VecDeque<usize>,
    bodies: HashMap<usize, Arc<Vec<u8>>>,
    bytes: usize,
}
impl Bases {
    fn remember(&mut self, key: usize, data: Arc<Vec<u8>>, limit: usize) {
        let cost = data.capacity().saturating_add(Self::ENTRY);
        if cost > limit || self.bodies.contains_key(&key) {
            return;
        }
        while self.bytes > limit - cost {
            let Some(old) = self.queue.pop_front().and_then(|k| self.bodies.remove(&k)) else { return };
            self.bytes -= old.capacity() + Self::ENTRY;
        }
        self.bytes += cost;
        self.queue.push_back(key);
        self.bodies.insert(key, data);
    }
    const ENTRY: usize = size_of::<usize>() + size_of::<(usize, Arc<Vec<u8>>)>();
}
#[derive(Default)]
struct Waiting<H: HashKind> {
    progress: Option<Progress>,
    loose: LooseBodies,
    registered: usize,
    offsets: HashMap<u64, Vec<usize>>,
    refs: HashMap<Id<H>, Vec<usize>>,
}

struct Resolver<'a, H: HashKind> {
    file: &'a File,
    offsets: HashMap<u64, usize>,
    ids: HashMap<Id<H>, usize>,
    cache: Mutex<Bases>,
    limit: usize,
}
impl<H: HashKind> Resolver<'_, H> {
    fn parent(&self, item: &Item<H>) -> Option<usize> {
        match item.entry {
            Entry::Whole(_) => None,
            Entry::Ofs(offset) => self.offsets.get(&offset).copied(),
            Entry::Ref(id) => self.ids.get(&id).copied(),
        }
    }
    fn reconstruct(&self, items: &[Item<H>], mut key: usize) -> Result<Arc<Vec<u8>>> {
        let mut chain = Vec::new();
        let mut scratch = Vec::new();
        let mut data = loop {
            if let Some(bytes) = self.cache.lock().map_err(|_| invalid())?.bodies.get(&key) {
                break bytes.clone();
            }
            let item = items.get(key).ok_or_else(invalid)?;
            if matches!(item.entry, Entry::Whole(_)) {
                pack::inflate(Region { file: self.file, pos: item.start, end: item.end }, item.size, &mut scratch)?;
                break Arc::new(std::mem::take(&mut scratch));
            }
            chain.push(key);
            if chain.len() > items.len() {
                return Err(invalid());
            }
            key = self.parent(item).ok_or_else(invalid)?;
        };
        while let Some(child) = chain.pop() {
            self.cache.lock().map_err(|_| invalid())?.remember(key, data.clone(), self.limit);
            let item = items.get(child).ok_or_else(invalid)?;
            pack::inflate(Region { file: self.file, pos: item.start, end: item.end }, item.size, &mut scratch)?;
            let mut next = Vec::new();
            delta::apply(&data, &scratch, &mut next)?;
            data = Arc::new(next);
            key = child;
        }
        Ok(data)
    }
    fn solve(
        &self,
        items: &[Item<H>],
        key: usize,
        offsets: &HashMap<u64, Vec<usize>>,
        refs: &HashMap<Id<H>, Vec<usize>>,
        loose: &LooseBodies,
    ) -> Result<(usize, Id<H>, ObjectKind)> {
        let parent = self.parent(items.get(key).ok_or_else(invalid)?).ok_or_else(invalid)?;
        let (_, kind) = items.get(parent).and_then(|item| item.resolved).ok_or_else(invalid)?;
        let data = self.reconstruct(items, key)?;
        let id = hash_object(kind, &data)?;
        if let Some(slot) = loose.as_ref().and_then(|slots| slots.get(key))
            && data.len() <= LOOSE_BODY
        {
            slot.set(data.to_vec()).map_err(|_| invalid())?;
        }
        // Only a base for a later wave is worth keeping. Leaves can dwarf the pack.
        if offsets.contains_key(&items.get(key).ok_or_else(invalid)?.offset) || refs.contains_key(&id) {
            self.cache.lock().map_err(|_| invalid())?.remember(key, data, self.limit);
        }
        Ok((key, id, kind))
    }
    fn resolve(&mut self, items: &mut [Item<H>], workers: usize) -> Result<bool> {
        self.advance(items, workers, &mut Waiting::default())
    }
    fn advance(&mut self, items: &mut [Item<H>], workers: usize, waiting: &mut Waiting<H>) -> Result<bool> {
        let Waiting { registered, offsets, refs, loose, progress } = waiting;
        let mut ready = Vec::new();
        for (key, item) in items.iter().enumerate().skip(*registered) {
            self.offsets.insert(item.offset, key);
            if let Some((id, _)) = item.resolved {
                self.ids.entry(id).or_insert(key);
                ready.extend(offsets.remove(&item.offset).unwrap_or_default());
                ready.extend(refs.remove(&id).unwrap_or_default());
            } else if self.parent(item).and_then(|i| items.get(i)).is_some_and(|base| base.resolved.is_some()) {
                ready.push(key);
            } else {
                match item.entry {
                    Entry::Ofs(off) => offsets.entry(off).or_default().push(key),
                    Entry::Ref(id) => refs.entry(id).or_default().push(key),
                    Entry::Whole(_) => return Err(invalid()),
                }
            }
        }
        *registered = items.len();
        while !ready.is_empty() {
            // Eviction can make even a tiny leaf rebuild a much larger ancestor.
            if workers > 1 {
                for &key in &ready {
                    let item = items.get(key).ok_or_else(invalid)?;
                    let parent = self.parent(item).and_then(|i| items.get(i)).ok_or_else(invalid)?;
                    let peak = item.work.max(parent.work);
                    items.get_mut(key).ok_or_else(invalid)?.work = peak;
                }
            }
            let chunks = wave::ranges(&ready, workers, self.limit, |key| {
                let item = items.get(key).ok_or_else(invalid)?;
                Ok(usize::try_from(item.work).unwrap_or(usize::MAX))
            })?;
            let run = |keys: &[usize]| {
                keys.iter().map(|&key| self.solve(items, key, offsets, refs, loose)).collect::<Result<Vec<_>>>()
            };
            let results = if chunks.len() < 2 {
                run(&ready)?
            } else {
                std::thread::scope(|scope| {
                    let mut handles = Vec::new();
                    for chunk in chunks {
                        handles.push(
                            std::thread::Builder::new().spawn_scoped(scope, move || run(chunk)).map_err(io_error)?,
                        );
                    }
                    let mut results = Vec::new();
                    for h in handles {
                        results.extend(h.join().map_err(|_| invalid())??);
                    }
                    Ok::<_, Error>(results)
                })?
            };
            ready.clear();
            for (key, id, kind) in results {
                let item = items.get_mut(key).ok_or_else(invalid)?;
                item.resolved = Some((id, kind));
                ready.extend(offsets.remove(&item.offset).unwrap_or_default());
                ready.extend(refs.remove(&id).unwrap_or_default());
                // A later delta with the same ID can depend on this very
                // base. Never redirect an already resolved edge to it.
                self.ids.entry(id).or_insert(key);
                if let Some(progress) = progress {
                    progress.update(progress.done + 1);
                }
            }
        }
        Ok(offsets.is_empty() && refs.is_empty())
    }
}
