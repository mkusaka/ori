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
}
impl<H: HashKind> Batch<H> {
    pub fn new(byte_limit: usize) -> Self {
        Self { limit: byte_limit, bytes: Vec::new(), slots: Vec::new(), order: Vec::new(), filling: false }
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

impl<H: HashKind> crate::ObjectStore<H> {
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
        if size <= 4096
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

    /// Display installed packed objects without rehashing. Not for verification or writes.
    pub fn read_display(&mut self, id: &Id<H>, into: &mut Vec<u8>) -> Result<ObjectKind> {
        into.clear();
        self.display_bytes(id, into, |_, _, _| Ok(())).map(|(kind, _)| kind)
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
        let mut run = 0;
        for (ordinal, id) in ids.iter().enumerate() {
            batch.slots.push(Ok(Slot::Stream(*id)));
            let location = catalog.as_ref().and_then(|packs| {
                packs.preferred(id).ok().flatten().or_else(|| {
                    packs
                        .iter()
                        .enumerate()
                        .find_map(|(pack, index)| index.find(id).ok().flatten().map(|off| (pack, off)))
                })
            });
            if let Some((pack, offset)) = location {
                batch.order.push((pack, offset, ordinal));
            } else {
                if let Some(packed) = batch.order.get_mut(run..) {
                    packed.sort_unstable();
                }
                batch.order.push((usize::MAX, 0, ordinal));
                run = batch.order.len();
            }
        }
        if let Some(packed) = batch.order.get_mut(run..) {
            packed.sort_unstable();
        }
        // Pack order groups repeated blobs. A single show needs only one page span per run.
        let mut previous = None;
        for &(_, _, ordinal) in &batch.order {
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
