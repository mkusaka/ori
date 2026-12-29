//! Indexed verification only. Treat offsets as proposed boundaries, never
//! as evidence of content. Verify every compressed stream and drain the
//! exact same bytes in file order for the pack digest.
use super::{Batch, Entry, PackIndex, invalid};
use crate::{delta, loose::Decoder, pack, receive::Item};
use fori_core::{Error, HashKind, ObjectDigest, ObjectHasher, Result};
use std::{
    fs::File,
    io::Read,
    os::unix::fs::FileExt,
    sync::{Mutex, mpsc},
    thread,
};

const PAGE: u64 = 256 << 10;
const MAX: u64 = 1 << 20;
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
    // reverse() checks strictly increasing offsets. Leave oversized
    // streams to the existing fixed-buffer serial scanner.
    let mut next = end;
    for &(start, _) in order.iter().rev() {
        if next - start > MAX {
            return Ok(None);
        }
        next = start;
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
        let (sender, replies) = mpsc::sync_channel(workers);
        for _ in 0..workers {
            let sender = sender.clone();
            let queue = &queue;
            let worker = move || -> Result<()> {
                let mut state = None;
                let mut buf = [0; 32768];
                loop {
                    // Reserve a place in the digest stream while claiming
                    // the page. Each worker holds only one outstanding page.
                    let mut rest = queue.lock().map_err(|_| invalid())?;
                    let Some(page) = Page::take(&mut rest, end) else { break };
                    let (tx, rx) = mpsc::sync_channel(0);
                    if sender.send(rx).is_err() {
                        break;
                    }
                    drop(rest);
                    let result = page.read::<H>(file, &mut state, &mut buf);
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
            let (bytes, mut entries) = rx.recv().map_err(|_| invalid())??;
            hash.update(&bytes);
            items.append(&mut entries);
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
    Ok(Some(Batch { items, checksum, tail: Vec::new() }))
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

    fn read<H: HashKind>(
        &self,
        file: &File,
        state: &mut Option<zlib_rs::Inflate>,
        buf: &mut [u8],
    ) -> Result<(Vec<u8>, Vec<Item<H>>)> {
        let mut bytes = vec![0; (self.end - self.start) as usize];
        file.read_exact_at(&mut bytes, self.start).map_err(super::super::io_error)?;
        let mut items = Vec::with_capacity(self.rows.len());
        for (i, &(offset, _)) in self.rows.iter().enumerate() {
            let end = self.rows.get(i + 1).map_or(self.end, |r| r.0);
            let raw = bytes.get((offset - self.start) as usize..(end - self.start) as usize).ok_or_else(invalid)?;
            let mut input = raw;
            let (entry, size) = pack::header::<H>(&mut input, offset)?;
            let start = end - input.len() as u64;
            let mut hash = match entry {
                Entry::Whole(kind) => Some((ObjectHasher::<H>::new(kind, size), kind)),
                _ => None,
            };
            let mut decoder = match state.take() {
                Some(z) => Decoder::reuse(&mut input, z),
                None => Decoder::new(&mut input),
            };
            let mut left = size;
            let mut work = size;
            loop {
                let n = decoder.read(buf).map_err(super::super::io_error)?;
                if n == 0 {
                    break;
                }
                let mut data = buf.get(..n).ok_or_else(invalid)?;
                if let Some((hash, _)) = &mut hash {
                    hash.update(data);
                } else if left == size {
                    work = delta::sizes(&mut data)
                        .map_or(u64::MAX, |(base, result)| base.saturating_add(size).saturating_add(result));
                }
                left = left.checked_sub(n as u64).ok_or_else(invalid)?;
            }
            *state = Some(decoder.state());
            if left != 0 || !input.is_empty() {
                return Err(invalid());
            }
            let resolved = match hash {
                Some((h, kind)) => Some((h.finish()?, kind)),
                None => None,
            };
            items.push(Item {
                offset,
                start,
                end,
                size,
                work,
                crc: crc32fast::hash(raw),
                entry,
                resolved,
                redundant: false,
            });
        }
        Ok((bytes, items))
    }
}
