//! Indexed verification only. Treat offsets as proposed boundaries, never
//! as evidence of content. Verify every compressed stream and drain the
//! exact same bytes in file order for the pack digest.
use super::{Batch, Entry, PackIndex, invalid};
use crate::{
    delta,
    loose::Decoder,
    pack,
    receive::{Incoming, Item, io_error},
};
use fori_core::{Error, HashKind, ObjectDigest, ObjectHasher, ObjectKind, Result, hash_object};
use std::{
    fs::File,
    io::{self, BufRead, BufReader, BufWriter, Read},
    os::unix::fs::FileExt,
    sync::{Mutex, mpsc},
    thread,
};

const PAGE: u64 = 256 << 10;
const MAX: u64 = 1 << 20;

// Keep only bodies referenced by OFS entries on this page. At the
// limit forget the entire generation; unresolved edges use Resolver.
const LOCAL: u64 = 256 << 10;
#[derive(Clone, Copy, Default)]
struct Slot {
    needed: bool,
    parent: Option<usize>,
    body: Option<(ObjectKind, usize, usize)>,
}
#[derive(Default)]
struct Scratch {
    state: Option<zlib_rs::Inflate>,
    slots: Vec<Slot>,
    base: Vec<u8>,
    data: Vec<u8>,
    result: Vec<u8>,
}
enum Block<H: HashKind> {
    Buffered(Vec<u8>, Vec<Item<H>>),
    Stream { offset: u64, end: u64 },
}
struct Page<'a> {
    rows: &'a [(u64, usize)],
    start: u64,
    end: u64,
}

pub(super) fn scan<H: HashKind>(idx: &PackIndex<H>, file: &File, len: u64) -> Result<Option<Batch<H>>> {
    if len < 2 << 20 || idx.count() < 128 {
        return Ok(None);
    }
    let workers = fori_core::threads(4);
    if workers < 2 {
        return Ok(None);
    }
    let end = len.checked_sub(H::LEN as u64).ok_or_else(invalid)?;
    let order = idx.reverse()?;
    if order.first().map(|r| r.0) != Some(12) || order.last().is_none_or(|r| r.0 >= end) {
        return Err(invalid());
    }
    let io = |e| Error::io("verify pack", &idx.path, e);
    let mut header = [0; 12];
    file.read_exact_at(&mut header, 0).map_err(io)?;
    if !matches!(header.get(..8), Some(b"PACK\0\0\0\x02" | b"PACK\0\0\0\x03"))
        || header.get(8..) != Some((idx.count() as u32).to_be_bytes().as_slice())
    {
        return Err(invalid());
    }
    let mut hash = H::Object::default();
    hash.update(&header);
    let queue = Mutex::new(order);
    let mut items = Vec::new();
    thread::scope(|scope| -> Result<()> {
        let mut handles = Vec::new();
        // One page is being digested. Bound the rest by *claim* order,
        // so a slow first page cannot let later results pile up.
        let (sender, replies) = mpsc::sync_channel(2 * workers - 1);
        for _ in 0..workers {
            let sender = sender.clone();
            let queue = &queue;
            let worker = move || -> Result<()> {
                let mut scratch = Scratch::default();
                let mut buf = [0; 32768];
                loop {
                    // Permit lookahead for ordinary pages. Oversized
                    // entries rendezvous with the writer before a new claim.
                    let mut rest = queue.lock().map_err(|_| invalid())?;
                    let Some(page) = Page::take(&mut rest, end) else { break };
                    let buffered = page.end - page.start <= PAGE;
                    let (tx, rx) = mpsc::sync_channel(usize::from(buffered));
                    if sender.send(rx).is_err() {
                        break;
                    }
                    drop(rest);
                    let result = page.read::<H>(file, &mut scratch, &mut buf);
                    if tx.send(result).is_err() {
                        break;
                    }
                }
                Ok(())
            };
            handles.push(thread::Builder::new().spawn_scoped(scope, worker).map_err(io)?);
        }
        drop(sender);
        for rx in replies {
            match rx.recv().map_err(|_| invalid())?? {
                Block::Buffered(bytes, mut entries) => {
                    hash.update(&bytes);
                    items.append(&mut entries);
                }
                Block::Stream { offset, end } => items.push(stream::<H>(file, offset, end, &mut hash)?),
            }
        }
        for handle in handles {
            handle.join().map_err(|_| invalid())??;
        }
        Ok(())
    })?;
    let checksum = hash.finish()?;
    let mut trailer = H::Bytes::default();
    file.read_exact_at(trailer.as_mut(), end).map_err(io)?;
    if checksum.as_bytes() != trailer.as_ref() {
        return Err(invalid());
    }
    Ok(Some(Batch { items, checksum, loose: None, tail: Vec::new() }))
}

impl<'a> Page<'a> {
    fn take(rest: &mut &'a [(u64, usize)], end: u64) -> Option<Self> {
        let &(start, _) = rest.first()?;
        let mut count = 1;
        for i in 1..rest.len().min(2048) {
            if rest.get(i + 1).map_or(end, |row| row.0) - start > PAGE {
                break;
            }
            count += 1;
        }
        let (rows, tail) = rest.split_at(count);
        *rest = tail;
        Some(Self { rows, start, end: tail.first().map_or(end, |row| row.0) })
    }

    fn read<H: HashKind>(&self, file: &File, scratch: &mut Scratch, buf: &mut [u8]) -> Result<Block<H>> {
        let len = self.end.checked_sub(self.start).ok_or_else(invalid)?;
        if len > MAX {
            return Ok(Block::Stream { offset: self.start, end: self.end });
        }
        let mut bytes = vec![0; len as usize];
        file.read_exact_at(&mut bytes, self.start).map_err(io_error)?;
        let mut items = Vec::with_capacity(self.rows.len());
        scratch.base.clear();
        scratch.slots.clear();
        scratch.slots.resize(self.rows.len(), Slot::default());
        for (i, &(offset, _)) in self.rows.iter().enumerate() {
            let end = self.rows.get(i + 1).map_or(self.end, |r| r.0);
            let raw = bytes.get((offset - self.start) as usize..(end - self.start) as usize).ok_or_else(invalid)?;
            let mut input = raw;
            let (entry, size) = pack::header::<H>(&mut input, offset)?;
            let start = end - input.len() as u64;
            if let Entry::Ofs(pos) = entry
                && size <= LOCAL
                && pos >= self.start
            {
                let parent = self.rows.binary_search_by_key(&pos, |r| r.0).map_err(|_| invalid())?;
                scratch.slots.get_mut(parent).ok_or_else(invalid)?.needed = true;
                scratch.slots.get_mut(i).ok_or_else(invalid)?.parent = Some(parent);
            }
            items.push(Item {
                offset,
                start,
                end,
                size,
                work: size,
                crc: crc32fast::hash(raw),
                entry,
                resolved: None,
                redundant: false,
            });
        }
        let mut first = 0;
        for (i, item) in items.iter_mut().enumerate() {
            let mut input =
                bytes.get((item.start - self.start) as usize..(item.end - self.start) as usize).ok_or_else(invalid)?;
            let slot = scratch.slots.get(i).ok_or_else(invalid)?;
            let parent = slot.parent.filter(|&p| p >= first).and_then(|p| scratch.slots.get(p)?.body);
            let needed = slot.needed;
            scratch.inflate(&mut input, buf, item, parent, needed)?;
            if !input.is_empty() {
                return Err(invalid());
            }
            if needed
                && let Some((_, kind)) = item.resolved
                && item.size <= LOCAL
            {
                let body = if parent.is_some() { &scratch.result } else { &scratch.data };
                if scratch.base.len() + body.len() > LOCAL as usize {
                    scratch.base.clear();
                    first = i;
                }
                let start = scratch.base.len();
                scratch.base.extend_from_slice(body);
                scratch.slots.get_mut(i).ok_or_else(invalid)?.body = Some((kind, start, scratch.base.len()));
            }
        }
        Ok(Block::Buffered(bytes, items))
    }
}

// Let the digest consumer stream a single oversized member through the
// ordinary bounded reader. One large object must not serialize the pack.
fn stream<H: HashKind>(file: &File, offset: u64, end: u64, hash: &mut H::Object) -> Result<Item<H>> {
    let mut input = Incoming::<H, _, _> {
        input: BufReader::with_capacity(65536, pack::Region { file, pos: offset, end }),
        file: BufWriter::new(io::sink()),
        hash: std::mem::take(hash),
        crc: crc32fast::Hasher::new(),
        pos: offset,
        error: None,
    };
    let (entry, size) = pack::header(&mut input, offset)?;
    let mut item =
        Item { offset, start: input.pos, end, size, work: size, crc: 0, entry, resolved: None, redundant: false };
    Scratch::default().inflate(&mut input, &mut [0; 32768], &mut item, None, false)?;
    if let Some(err) = input.error {
        return Err(io_error(err));
    }
    if input.pos != end {
        return Err(invalid());
    }
    item.crc = input.crc.finalize();
    *hash = input.hash;
    Ok(item)
}

impl Scratch {
    fn inflate<H: HashKind>(
        &mut self,
        input: impl BufRead,
        buf: &mut [u8],
        item: &mut Item<H>,
        parent: Option<(ObjectKind, usize, usize)>,
        needed: bool,
    ) -> Result<()> {
        let Scratch { state, base, data, result, .. } = self;
        let size = item.size;
        let mut hash = match item.entry {
            Entry::Whole(kind) => Some((ObjectHasher::<H>::new(kind, size), kind)),
            _ => None,
        };
        let keep = parent.is_some() || (needed && hash.is_some() && size <= LOCAL);
        data.clear();
        let mut decoder = match state.take() {
            Some(z) => Decoder::reuse(input, z),
            None => Decoder::new(input),
        };
        let mut left = size;
        loop {
            let n = decoder.read(buf).map_err(io_error)?;
            if n == 0 {
                break;
            }
            let mut part = buf.get(..n).ok_or_else(invalid)?;
            let first = left == size;
            left = left.checked_sub(n as u64).ok_or_else(invalid)?;
            if keep {
                data.extend_from_slice(part);
            }
            if let Some((hash, _)) = &mut hash {
                hash.update(part);
            } else if first {
                item.work = delta::sizes(&mut part)
                    .map_or(u64::MAX, |(base, result)| base.saturating_add(size).saturating_add(result));
            }
        }
        *state = Some(decoder.state());
        if left != 0 {
            return Err(invalid());
        }
        item.resolved = match (hash, parent) {
            (Some((h, kind)), _) => Some((h.finish()?, kind)),
            (None, Some((kind, start, end))) if delta::sizes(&mut data.as_slice())?.1 <= LOCAL => {
                delta::apply(base.get(start..end).ok_or_else(invalid)?, data, result)?;
                Some((hash_object(kind, result)?, kind))
            }
            _ => None,
        };
        Ok(())
    }
}
