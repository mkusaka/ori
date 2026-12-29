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
}
impl<H: HashKind> Batch<H> {
    pub fn new(byte_limit: usize) -> Self {
        Self { limit: byte_limit, bytes: Vec::new(), slots: Vec::new(), order: Vec::new() }
    }
}

impl<H: HashKind> Reader<'_, H> {
    pub fn stream(&mut self, id: &Id<H>, out: &mut impl Write) -> Result<ObjectKind> {
        self.get::<true, _>(id, Some(out), |_, _, _| Ok(())).map(|(kind, _)| kind)
    }

    pub fn read(&mut self, id: &Id<H>, into: &mut Vec<u8>) -> Result<ObjectKind> {
        into.clear();
        self.stream(id, into)
    }

    /// Display installed packed objects without rehashing. Not for verification or writes.
    pub fn read_display(&mut self, id: &Id<H>, into: &mut Vec<u8>) -> Result<ObjectKind> {
        into.clear();
        self.get::<false, _>(id, Some(into), |_, _, _| Ok(())).map(|(kind, _)| kind)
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
        let catalog = self.store.indexes(false).ok();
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
        for &(_, _, ordinal) in &batch.order {
            let Some(id) = ids.get(ordinal) else { continue };
            let start = batch.bytes.len();
            let available = batch.limit.saturating_sub(start);
            let mut stream = false;
            let fit = |_: &mut Vec<u8>, _, size| {
                if size > available as u64 {
                    stream = true;
                    return Err(Error::unsupported("object exceeds batch page"));
                }
                Ok(())
            };
            let output = Some(&mut batch.bytes);
            let result =
                if display { self.get::<false, _>(id, output, fit) } else { self.get::<true, _>(id, output, fit) };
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
