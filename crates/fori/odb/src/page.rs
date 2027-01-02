use crate::Reader;
use fori_core::{Error, HashKind, Id, ObjectKind, Result};
use std::io::Write;
use std::ops::Range;

/// A result borrows the page until the caller has consumed all relevant ordinals.
#[derive(Debug)]
pub enum Body<'a, H: HashKind> {
    Bytes(ObjectKind, &'a [u8]),
    /// The body would exceed the page budget. Stream this ID separately.
    Stream(Id<H>),
}

enum Slot<H: HashKind> {
    Span(ObjectKind, Range<usize>),
    Stream(Id<H>),
}

pub struct Batch<H: HashKind> {
    limit: usize,
    bytes: Vec<u8>,
    slots: Vec<Result<Slot<H>>>,
    order: Vec<(usize, u64, usize)>,
    filling: bool,
    check_packed_size: bool,
}
impl<H: HashKind> Batch<H> {
    pub fn new(byte_limit: usize) -> Self {
        Self {
            limit: byte_limit,
            bytes: Vec::new(),
            slots: Vec::new(),
            order: Vec::new(),
            filling: false,
            check_packed_size: false,
        }
    }

    /// Skip decoding oversize packed bodies that the caller will read separately.
    pub fn check_packed_size(mut self) -> Self {
        self.check_packed_size = true;
        self
    }
    /// Decodes nothing only to drop it, for a caller that reads what is left
    /// one by one anyway: the last body may pass the limit by at most as much,
    /// and the rest of a full page is left to be streamed, unread.
    pub fn filling(byte_limit: usize) -> Self {
        Self { filling: true, ..Self::new(byte_limit) }
    }
}

pub(super) struct Cached<H: HashKind> {
    id: Id<H>,
    kind: ObjectKind,
    bytes: Vec<u8>,
}

/// The result of one request of `ObjectStore::read_all`.
pub type Read = (Result<ObjectKind>, Vec<u8>);

impl<H: HashKind> crate::ObjectStore<H> {
    /// Reads a known list of small objects for a caller that keeps every body.
    /// Packs are decoded front to back with one reader to bound the pack
    /// cache; results preserve input order and individual errors.
    pub fn read_all(&self, ids: &[Id<H>]) -> Result<Vec<Read>> {
        let mut order = Vec::new();
        pack_order(self.indexes(false).ok().as_ref(), ids, &mut order);
        let mut reader = self.reader();
        let mut read: Vec<(usize, Read)> = Vec::with_capacity(ids.len());
        for (_, _, at) in order {
            if let Some(id) = ids.get(at) {
                let mut data = Vec::new();
                let kind = if self.shows() {
                    match read.last() {
                        Some((last, (Ok(kind), bytes))) if ids.get(*last) == Some(id) => {
                            data = bytes.clone();
                            Ok(*kind)
                        }
                        _ => reader
                            .get::<false, _>(id, Some(&mut data), |out, _, size| {
                                // The batch already owns every body; don't copy into the display cache.
                                out.reserve_exact(size.min(1 << 20) as usize);
                                Ok(())
                            })
                            .map(|(kind, _)| kind),
                    }
                } else {
                    reader.read(id, &mut data)
                };
                read.push((at, (kind, data)));
            }
        }
        read.sort_unstable_by_key(|(at, _)| *at);
        if read.len() != ids.len() {
            return Err(Error::corrupt("object batch lost a request"));
        }
        Ok(read.into_iter().map(|(_, result)| result).collect())
    }

    /// Bound the delta cache for a display command that retains decoded bodies itself.
    pub fn limit_delta_cache(&mut self, bytes: usize) {
        self.options.delta_cache_bytes = Some(self.options.delta_cache_bytes.unwrap_or(bytes).min(bytes));
    }

    /// Share small display bodies between a patch walk and its tree and blob readers.
    /// Strict reads never consult this command-local cache.
    pub fn reuse_display_bodies(&mut self) {
        self.packs.display.resize_with(256, Default::default);
    }
}

impl<H: HashKind> Reader<'_, H> {
    fn display_bytes(
        &mut self,
        id: &Id<H>,
        out: &mut Vec<u8>,
        mut prefix: impl FnMut(&mut Vec<u8>, ObjectKind, u64) -> Result<()>,
    ) -> Result<(ObjectKind, u64)> {
        let slot = id.as_bytes().first().and_then(|&b| self.store.packs.display.get(usize::from(b)));
        if let Some(slot) = slot
            && let Ok(entry) = slot.lock()
            && let Some(hit) = entry.as_ref().filter(|item| item.id == *id)
        {
            let size = hit.bytes.len() as u64;
            prefix(out, hit.kind, size)?;
            out.extend_from_slice(&hit.bytes);
            return Ok((hit.kind, size));
        }
        let start = out.len();
        let (kind, size) = self.get::<false, _>(id, Some(out), prefix)?;
        if size <= 16384
            && let Some(slot) = slot
            && let Ok(mut entry) = slot.lock()
            && let Some(bytes) = out.get(start..)
        {
            let mut buf = entry.take().map_or_else(Vec::new, |item| item.bytes);
            buf.clear();
            buf.reserve_exact(bytes.len());
            buf.extend_from_slice(bytes);
            *entry = Some(Cached { id: *id, kind, bytes: buf });
        }
        Ok((kind, size))
    }

    pub fn stream(&mut self, id: &Id<H>, out: &mut impl Write) -> Result<ObjectKind> {
        // As in Git, a command that only shows history does not hash packed bodies again.
        if self.store.shows() {
            return self.get::<false, _>(id, Some(out), |_, _, _| Ok(())).map(|(kind, _)| kind);
        }
        self.get::<true, _>(id, Some(out), |_, _, _| Ok(())).map(|(kind, _)| kind)
    }

    pub fn read(&mut self, id: &Id<H>, into: &mut Vec<u8>) -> Result<ObjectKind> {
        into.clear();
        self.stream(id, into)
    }

    pub(super) fn read_verified(&mut self, id: &Id<H>, into: &mut Vec<u8>) -> Result<ObjectKind> {
        into.clear();
        self.get::<true, _>(id, Some(into), |_, _, _| Ok(())).map(|(kind, _)| kind)
    }

    /// Classify a root or an already walked object without reading a body or delta size.
    pub fn link_kind(&mut self, id: &Id<H>) -> Result<ObjectKind> {
        if let Some(kind) = self.packed_link_kind(id) {
            return Ok(kind);
        }
        self.links_only = true;
        let result = self.get::<true, std::io::Sink>(id, None, |_, _, _| Ok(()));
        self.links_only = false;
        result.map(|(kind, _)| kind)
    }

    /// Verify link-bearing bodies; for blobs consult only the stored header chain.
    pub fn read_links(&mut self, id: &Id<H>, into: &mut Vec<u8>) -> Result<ObjectKind> {
        into.clear();
        if let Some(result) = self.read_prepared_links(id, into) {
            if result.is_ok() {
                self.note_link_read(id, true);
                return result;
            }
            // The ordinary reader can recover from another installed copy.
            into.clear();
        }
        self.note_link_read(id, false);
        self.links_only = true;
        let result = self.get::<true, _>(id, Some(into), |_, _, _| Ok(()));
        self.links_only = false;
        result.map(|(kind, _)| kind)
    }

    /// Verify this exact loose pathname, optionally retaining its link body.
    /// Blob candidates are hashed without buffering their bodies.
    pub fn verify_loose_at(
        &mut self,
        path: &std::path::Path,
        id: &Id<H>,
        links: Option<&mut Vec<u8>>,
    ) -> Result<ObjectKind> {
        struct Body<'a>(Option<&'a mut Vec<u8>>);
        impl Write for Body<'_> {
            fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
                if let Some(out) = &mut self.0 {
                    out.extend_from_slice(bytes);
                }
                Ok(bytes.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        let file = std::fs::File::open(path).map_err(|e| Error::io("open loose object", path, e))?;
        let (_, buf, state) = self.loose_scratch();
        let mut body = Body(links);
        super::loose::decode_with(
            super::loose::Input::new(file, buf),
            state,
            path,
            id,
            Some(&mut body),
            false,
            |out, kind, _| {
                if kind == ObjectKind::Blob {
                    out.0 = None;
                }
                Ok(true)
            },
        )
        .map(|(kind, _)| kind)
    }

    /// Display installed packed objects without rehashing. Not for verification or writes.
    pub fn read_display(&mut self, id: &Id<H>, into: &mut Vec<u8>) -> Result<ObjectKind> {
        into.clear();
        self.display_bytes(id, into, |_, _, _| Ok(())).map(|(kind, _)| kind)
    }

    /// Read a bounded page of headers in pack order, returning each result
    /// at its input ordinal. No object body is decoded for the output.
    pub fn headers_in_pack_order(
        &mut self,
        ids: &[Id<H>],
    ) -> Result<impl Iterator<Item = Result<(ObjectKind, u64)>> + use<H>> {
        let catalog = self.store.indexes(false)?;
        let hinted = self.ordered_header_hints(&catalog);
        let mut order = Vec::with_capacity(ids.len());
        pack_order(Some(&catalog), ids, &mut order);
        let mut results = Vec::with_capacity(ids.len());
        results.resize_with(ids.len(), || None);
        for (slot, offset, at) in order {
            if let Some((id, result)) = ids.get(at).zip(results.get_mut(at)) {
                if hinted {
                    self.hint_ordered_header(&catalog, *id, slot, offset);
                }
                *result = Some(self.header(id));
            }
        }
        Ok(results.into_iter().map(|result| result.ok_or_else(|| Error::corrupt("object batch lost a header"))?))
    }

    /// Performs all requests, including those following a failed read. The iterator
    /// has exactly one result per input ID; no errors are raised out of order.
    pub fn read_into<'a>(
        &mut self,
        ids: &[Id<H>],
        batch: &'a mut Batch<H>,
    ) -> impl ExactSizeIterator<Item = Result<Body<'a, H>>> + use<'a, H> {
        self.read_for_display_if(false, ids, batch)
    }

    /// Like `read_into`, but only for display, as with `read_display`.
    pub fn display_into<'a>(
        &mut self,
        ids: &[Id<H>],
        batch: &'a mut Batch<H>,
    ) -> impl ExactSizeIterator<Item = Result<Body<'a, H>>> + use<'a, H> {
        self.read_for_display_if(true, ids, batch)
    }

    /// Keep a single iterator type when the caller selects verification at runtime.
    pub fn read_for_display_if<'a>(
        &mut self,
        display: bool,
        ids: &[Id<H>],
        batch: &'a mut Batch<H>,
    ) -> impl ExactSizeIterator<Item = Result<Body<'a, H>>> + use<'a, H> {
        batch.slots.clear();
        batch.bytes.clear();
        batch.order.clear();
        // Locations are hints only. A miss can refresh the reader snapshot,
        // so never move a request across one. The ordinary read still handles
        // loose copies, replacement packs and corrupt deltas.
        // One patch pair has no third read to group. Don't look up both IDs
        // for sorting before the display cache can answer either of them.
        let catalog = if display && ids.len() <= 2 { None } else { self.store.indexes(false).ok() };
        if ids.len() >= 64
            && let Some(packs) = &catalog
        {
            // Placement is a hint. The actual reads below report failures.
            let _ = packs.bulk();
        }
        batch.slots.extend(ids.iter().map(|id| Ok(Slot::Stream(*id))));
        pack_order(catalog.as_ref(), ids, &mut batch.order);
        // Pack order groups repeated blobs. A single show needs only one page span per run.
        let mut previous = None;
        for &(pack, _, ordinal) in &batch.order {
            let Some(id) = ids.get(ordinal) else { continue };
            if display
                && let Some((last, pos)) = previous
                && last == id
                && let Some(Ok(Slot::Span(kind, span))) = batch.slots.get(pos)
            {
                let shared = Slot::Span(*kind, span.clone());
                if let Some(result) = batch.slots.get_mut(ordinal) {
                    *result = Ok(shared);
                }
                continue;
            }
            previous = Some((id, ordinal));
            let start = batch.bytes.len();
            if batch.filling && start >= batch.limit {
                continue;
            }
            let available = if batch.filling { batch.limit } else { batch.limit.saturating_sub(start) };
            if batch.check_packed_size
                && pack != usize::MAX
                && self.header(id).is_ok_and(|(_, size)| size > available as u64)
            {
                continue;
            }
            let mut stream = false;
            let fit = |_: &mut Vec<u8>, _, size| {
                if size > available as u64 {
                    stream = true;
                    return Err(Error::unsupported("object exceeds batch page"));
                }
                Ok(())
            };
            let result = if display || self.store.shows() {
                self.display_bytes(id, &mut batch.bytes, fit)
            } else {
                self.get::<true, _>(id, Some(&mut batch.bytes), fit)
            };
            let slot = match result {
                Ok((kind, _)) => Ok(Slot::Span(kind, start..batch.bytes.len())),
                Err(_) if stream => Ok(Slot::Stream(*id)),
                Err(e) => {
                    batch.bytes.truncate(start);
                    Err(e)
                }
            };
            if let Some(result) = batch.slots.get_mut(ordinal) {
                *result = slot;
            }
        }
        let bytes = &batch.bytes;
        batch.slots.drain(..).map(move |slot| match slot? {
            Slot::Stream(id) => Ok(Body::Stream(id)),
            Slot::Span(kind, span) => {
                Ok(Body::Bytes(kind, bytes.get(span).ok_or_else(|| Error::corrupt("invalid object span"))?))
            }
        })
    }
}

// Sorts by pack and offset. An ID found in no pack keeps its place, and no
// other request moves across it.
fn pack_order<H: HashKind>(
    catalog: Option<&crate::pack::Catalog<H>>,
    ids: &[Id<H>],
    order: &mut Vec<(usize, u64, usize)>,
) {
    let mut run = 0;
    let mut previous = None;
    let mut location = None;
    for (ordinal, id) in ids.iter().enumerate() {
        if previous != Some(id) {
            previous = Some(id);
            location = catalog.and_then(|packs| {
                packs.preferred(id).ok().flatten().or_else(|| {
                    packs
                        .iter()
                        .enumerate()
                        .find_map(|(pack, index)| index.find(id).ok().flatten().map(|off| (pack, off)))
                })
            });
        }
        if let Some((pack, offset)) = location {
            order.push((pack, offset, ordinal));
        } else {
            if let Some(packed) = order.get_mut(run..) {
                packed.sort_unstable();
            }
            order.push((usize::MAX, 0, ordinal));
            run = order.len();
        }
    }
    if let Some(packed) = order.get_mut(run..) {
        packed.sort_unstable();
    }
}
